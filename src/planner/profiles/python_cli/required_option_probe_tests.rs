//! Required-option behavior probe tests.
//!
//! Known limits that intentionally stay `failed` because the output does not
//! change (the probe reports the fact, not that the option is ignored):
//! - a number that only affects layout, e.g. `--width` on short lines;
//! - numbers that do not change the result, e.g. `--seed`, `--timeout`, `--retries`;
//! - choices that give the same result for the input, e.g. `--encoding` on ASCII input;
//! - a config-file option whose content does not affect the input;
//! - subcommands `{add,list}` are treated as choices (failed, as before).

use std::path::Path;

use crate::planner::profile::{DomainProfile, ProfileBehaviorProbeReport};

use super::PythonCliProfile;
use super::required_option_probe;

const GOAL: &str = "--pattern で行を絞り込む CLI コマンドを作ってください";
const FIXTURES: &str = "tests/corpus/apps/python-cli-required-option-probe/fixtures";
const ISSUE1563_FIXTURES: &str = "tests/corpus/apps/issue1563-required-option-kinds/fixtures";
const ISSUE1587_FIXTURES: &str = "tests/corpus/apps/issue1587-python-cli-no-help/fixtures";

fn stage_fixture_from(dir: &Path, base: &str, fixture: &str) {
    let target = dir.join("src/app/main.py");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(base)
        .join(fixture);
    let content = std::fs::read_to_string(source).unwrap();
    std::fs::write(target, content).unwrap();
}

fn stage_fixture(dir: &Path, fixture: &str) {
    stage_fixture_from(dir, FIXTURES, fixture);
}

fn stage_issue1563_fixture(dir: &Path, fixture: &str) {
    stage_fixture_from(dir, ISSUE1563_FIXTURES, fixture);
}

fn stage_issue1587_fixture(dir: &Path, fixture: &str) {
    stage_fixture_from(dir, ISSUE1587_FIXTURES, fixture);
}

fn stage_script(dir: &Path, script: &str) {
    let target = dir.join("src/app/main.py");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(target, script).unwrap();
}

fn run_probe(dir: &Path, goal: &str) -> ProfileBehaviorProbeReport {
    PythonCliProfile
        .behavior_probe(dir, goal, &[], false)
        .unwrap()
}

fn evidence(dir: &Path, report: &ProfileBehaviorProbeReport) -> serde_json::Value {
    let path = report.evidence_path.as_deref().unwrap();
    serde_json::from_str(&std::fs::read_to_string(dir.join(path)).unwrap()).unwrap()
}

#[test]
fn working_required_option_cli_passes_with_built_in_pattern_goal() {
    let dir = tempfile::tempdir().unwrap();
    stage_fixture(dir.path(), "working_cli.py");

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["status"], "pass");
    assert_eq!(value["ok"], true);
    assert_eq!(value["reasons"], serde_json::json!([]));
    let details = &value["details"];
    assert_eq!(details["mode"], "required_option_pattern");
    assert_eq!(details["option"], "--pattern");
    assert_eq!(details["positional_file_required"], true);
    assert_eq!(details["first_exit_code"], 0);
    assert_eq!(details["second_exit_code"], 0);
    assert_eq!(details["third_exit_code"], 0);
    assert_eq!(details["unknown_exit_code"], 2);
    assert_eq!(details["changed_by_input"], true);
    assert_eq!(details["changed_by_value"], true);
    assert!(details.get("entrypoint").is_some(), "{details}");
    assert!(details.get("first_stdout").is_some(), "{details}");
    assert!(details.get("second_stdout").is_some(), "{details}");
    assert!(details.get("first_stderr").is_some(), "{details}");
    assert!(details.get("second_stderr").is_some(), "{details}");
    let file = details["first_fixture_file"].as_str().unwrap();
    assert!(dir.path().join(file).is_file(), "{file}");
    assert!(
        std::fs::read_to_string(dir.path().join(file))
            .unwrap()
            .contains("alpha one"),
        "{file}"
    );
}

#[test]
fn working_stdin_only_required_option_cli_passes_without_positional_file() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--pattern", required=True)
args = parser.parse_args()
for line in sys.stdin:
    if args.pattern in line:
        print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "pass", "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["details"]["positional_file_required"], false);
    assert!(value["details"]["first_fixture_file"].is_null());
}

#[test]
fn cli_that_ignores_pattern_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_fixture(dir.path(), "ignores_pattern_cli.py");

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("stdout_not_changed_by_value")),
        "{:?}",
        report.reasons
    );
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("printed_non_matching_line")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn broken_required_option_cli_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_fixture(dir.path(), "broken_cli.py");

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("first_exit_code:Some(1)")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn required_option_not_named_in_request_is_not_guessed() {
    let dir = tempfile::tempdir().unwrap();
    stage_fixture(dir.path(), "working_cli.py");

    let report = run_probe(dir.path(), "Create a CLI that filters lines");

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["details"]["option"], "--pattern");
    assert_eq!(value["details"]["option_kind"], "text");
    assert_eq!(value["details"]["request_names_option"], false);
}

#[test]
fn help_without_the_named_option_falls_back_to_current_probe() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import sys

if "--help" in sys.argv:
    print("usage: tool")
    raise SystemExit(0)
raise SystemExit(2)
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("first_exit_code:Some(2)")),
        "{:?}",
        report.reasons
    );
    let value = evidence(dir.path(), &report);
    assert!(value["details"].get("mode").is_none(), "{value}");
}

#[test]
fn nonzero_help_falls_back_to_unchanged_current_probe() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import sys

if "--help" in sys.argv:
    print("usage: tool --pattern PATTERN", file=sys.stderr)
    raise SystemExit(1)
data = sys.stdin.read().strip()
print("out:" + data)
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "pass", "{report:?}");
    let value = evidence(dir.path(), &report);
    assert!(value["details"].get("mode").is_none(), "{value}");
    assert_eq!(value["details"]["changed_by_input"], true);
}

#[test]
fn cli_accepting_unknown_option_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("file")
parser.add_argument("--pattern", required=True)
args, _ = parser.parse_known_args()
with open(args.file, encoding="utf-8") as handle:
    for line in handle:
        if args.pattern in line:
            print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("unknown_option_exit_code")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn probe_returns_none_when_request_names_no_pattern_option() {
    let dir = tempfile::tempdir().unwrap();
    stage_fixture(dir.path(), "working_cli.py");
    let entrypoint = dir.path().join("src/app/main.py");

    let result = required_option_probe::probe(dir.path(), &entrypoint, "Create a CLI").unwrap();

    let report = result.expect("a help-declared required option is probed without request naming");
    assert_eq!(report.status, "pass", "{report:?}");
}

#[test]
fn readme_pattern_is_never_a_value_source() {
    let dir = tempfile::tempdir().unwrap();
    stage_fixture(dir.path(), "working_cli.py");
    std::fs::write(
        dir.path().join("README.md"),
        "Use --pattern to filter lines:\n\n```bash\npython3 src/app/main.py data.txt --pattern default\n```\n",
    )
    .unwrap();

    let report = run_probe(dir.path(), "Create a CLI that filters lines");

    assert_eq!(report.status, "pass", "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["details"]["option"], "--pattern");
    assert_ne!(value["details"]["first_option_value"], "default");
    assert_ne!(value["details"]["second_option_value"], "default");
}

#[test]
fn readme_value_does_not_hide_an_ignored_option() {
    let dir = tempfile::tempdir().unwrap();
    stage_fixture(dir.path(), "ignores_pattern_cli.py");
    std::fs::write(
        dir.path().join("README.md"),
        "Use --pattern to filter lines:\n\n```bash\npython3 src/app/main.py data.txt --pattern default\n```\n",
    )
    .unwrap();

    let report = run_probe(dir.path(), "Create a CLI that filters lines");

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("stdout_not_changed_by_value")),
        "{:?}",
        report.reasons
    );
    let value = evidence(dir.path(), &report);
    assert_ne!(value["details"]["first_option_value"], "default");
    assert_ne!(value["details"]["second_option_value"], "default");
}

#[test]
fn cli_printing_non_matching_lines_with_prefix_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("file")
parser.add_argument("--pattern", required=True)
args = parser.parse_args()
with open(args.file, encoding="utf-8") as handle:
    for line in handle:
        text = line.rstrip("\n")
        if args.pattern in text:
            print(text)
        else:
            print("skip: " + text)
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("printed_non_matching_line")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn working_numbered_output_cli_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("file")
parser.add_argument("--pattern", required=True)
args = parser.parse_args()
with open(args.file, encoding="utf-8") as handle:
    for index, line in enumerate(handle, 1):
        if args.pattern in line:
            print(f"{index}: {line.rstrip("\n")}")
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
}

#[test]
fn working_required_text_option_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_issue1563_fixture(dir.path(), "working_text_cli.py");

    let report = run_probe(dir.path(), "Create a CLI that filters lines by keyword");

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    let details = &value["details"];
    assert_eq!(details["option"], "--keyword");
    assert_eq!(details["option_kind"], "text");
    assert_eq!(details["request_names_option"], false);
    assert_eq!(details["first_option_value"], "alpha");
    assert_eq!(details["second_option_value"], "bravo");
    assert_eq!(details["changed_by_input"], true);
    assert_eq!(details["changed_by_value"], true);
}

#[test]
fn working_required_number_option_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_issue1563_fixture(dir.path(), "working_number_cli.py");

    let report = run_probe(dir.path(), "Create a CLI with a required number option");

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    let details = &value["details"];
    assert_eq!(details["option"], "--count");
    assert_eq!(details["option_kind"], "number");
    assert_eq!(details["first_option_value"], "1");
    assert_eq!(details["second_option_value"], "4");
    assert_eq!(details["changed_by_input"], true);
    assert_eq!(details["changed_by_value"], true);
}

#[test]
fn working_required_choice_option_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_issue1563_fixture(dir.path(), "working_choice_cli.py");

    let report = run_probe(dir.path(), "Create a CLI with a required choice option");

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    let details = &value["details"];
    assert_eq!(details["option"], "--order");
    assert_eq!(details["option_kind"], "choice");
    assert_eq!(details["first_option_value"], "asc");
    assert_eq!(details["second_option_value"], "desc");
    assert_eq!(details["changed_by_input"], true);
    assert_eq!(details["changed_by_value"], true);
}

#[test]
fn working_required_file_option_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_issue1563_fixture(dir.path(), "working_file_cli.py");

    let report = run_probe(dir.path(), "Create a CLI with a required file option");

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    let details = &value["details"];
    assert_eq!(details["option"], "--prefix-file");
    assert_eq!(details["option_kind"], "file");
    assert_eq!(details["changed_by_input"], true);
    assert_eq!(details["changed_by_value"], true);
    let first = details["first_option_value"].as_str().unwrap();
    let second = details["second_option_value"].as_str().unwrap();
    assert_ne!(first, second);
    let first_text = std::fs::read_to_string(dir.path().join(first)).unwrap();
    let second_text = std::fs::read_to_string(dir.path().join(second)).unwrap();
    assert_ne!(first_text, second_text);
    assert!(first_text.contains("alpha one"), "{first_text}");
    assert!(second_text.contains("alpha three"), "{second_text}");
}

#[test]
fn required_option_that_ignores_value_still_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_issue1563_fixture(dir.path(), "ignores_option_cli.py");

    let report = run_probe(dir.path(), "Create a CLI with a required number option");

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("stdout_not_changed_by_value")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn broken_required_number_option_cli_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_issue1563_fixture(dir.path(), "broken_option_cli.py");

    let report = run_probe(dir.path(), "Create a CLI with a required number option");

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("first_exit_code:Some(1)")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn single_choice_option_is_partial_not_checked() {
    let dir = tempfile::tempdir().unwrap();
    stage_issue1563_fixture(dir.path(), "underivable_single_choice_cli.py");

    let report = run_probe(dir.path(), "Create a CLI with a required choice option");

    assert_eq!(report.status, "partial", "{report:?}");
    assert_eq!(
        report.reasons,
        vec!["python_cli_behavior_probe_not_checked:single_choice".to_string()]
    );
    let value = evidence(dir.path(), &report);
    assert_eq!(value["status"], "partial");
    assert_eq!(value["ok"], false);
    assert_eq!(value["details"]["not_checked_reason"], "single_choice");
}

#[test]
fn refused_text_number_and_file_values_are_partial_not_checked() {
    let dir = tempfile::tempdir().unwrap();
    stage_issue1563_fixture(dir.path(), "underivable_refused_value_cli.py");

    let report = run_probe(dir.path(), "Create a CLI with a required option");

    assert_eq!(report.status, "partial", "{report:?}");
    assert_eq!(
        report.reasons,
        vec!["python_cli_behavior_probe_not_checked:argparse_refused_text_number_file".to_string()]
    );
    let value = evidence(dir.path(), &report);
    assert_eq!(value["status"], "partial");
    assert_eq!(value["ok"], false);
}

fn workspace_root_names(dir: &Path) -> Vec<String> {
    let mut names = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name != ".commandagent")
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[test]
fn request_named_optional_pattern_ignored_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--pattern")
parser.parse_args()
for line in sys.stdin:
    print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("stdout_not_changed_by_value")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn request_named_optional_pattern_with_required_file_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("--pattern")
parser.add_argument("file")
args = parser.parse_args()
with open(args.file, encoding="utf-8") as handle:
    for line in handle:
        if args.pattern in line:
            print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["details"]["option"], "--pattern");
}

#[test]
fn required_pattern_fixed_missing_file_after_parse_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("--pattern", required=True)
parser.parse_args()
open("fixed-missing-file.txt", encoding="utf-8").read()
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("first_exit_code:Some(1)")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn required_pattern_parser_error_after_parse_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("--pattern", required=True)
args = parser.parse_args()
parser.error("not implemented")
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("first_exit_code:Some(2)")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn required_prefix_text_option_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--prefix", required=True)
args = parser.parse_args()
for line in sys.stdin:
    print(args.prefix + line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), "Create a CLI that prefixes each line");

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["details"]["option"], "--prefix");
    assert_eq!(value["details"]["option_kind"], "text");
}

#[test]
fn required_exclude_text_option_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--exclude", required=True)
args = parser.parse_args()
for line in sys.stdin:
    if args.exclude not in line:
        print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), "Create a CLI that excludes matching lines");

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["details"]["option"], "--exclude");
    assert_eq!(value["details"]["option_kind"], "text");
}

#[test]
fn required_prefix_ignored_option_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--prefix", required=True)
parser.parse_args()
for line in sys.stdin:
    print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), "Create a CLI that prefixes each line");

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("stdout_not_changed_by_value")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn required_positional_file_only_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("file")
args = parser.parse_args()
with open(args.file, encoding="utf-8") as handle:
    print(handle.read().upper(), end="")
"#,
    );

    let report = run_probe(dir.path(), "Create a CLI that uppercases a file");

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["details"]["option"], "file");
    assert_eq!(value["details"]["option_kind"], "file");
    assert_eq!(value["details"]["option_is_positional"], true);
}

#[test]
fn required_positional_file_not_read_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("file")
parser.parse_args()
print("fixed text")
"#,
    );

    let report = run_probe(dir.path(), "Create a CLI that reads a file");

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("stdout_not_changed")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn required_output_keeps_preexisting_workspace_file() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--output", required=True)
args = parser.parse_args()
text = sys.stdin.read()
with open(args.output, "w", encoding="utf-8") as handle:
    handle.write(text)
print(args.output + ":" + text)
"#,
    );
    std::fs::write(dir.path().join("alpha"), "keep me").unwrap();
    let before = workspace_root_names(dir.path());
    assert!(before.iter().any(|name| name == "alpha"));

    let report = run_probe(dir.path(), "Create a CLI that writes to an output name");

    assert_eq!(report.status, "pass", "{report:?}");
    assert_eq!(workspace_root_names(dir.path()), before);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("alpha")).unwrap(),
        "keep me"
    );
}

#[test]
fn required_output_cleans_created_workspace_files() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--output", required=True)
args = parser.parse_args()
text = sys.stdin.read()
with open(args.output, "w", encoding="utf-8") as handle:
    handle.write(text)
print(args.output + ":" + text)
"#,
    );
    let before = workspace_root_names(dir.path());
    assert!(before.iter().any(|name| name == "src"));

    let report = run_probe(dir.path(), "Create a CLI that writes to an output name");

    assert_eq!(report.status, "pass", "{report:?}");
    assert_eq!(workspace_root_names(dir.path()), before);
}

#[test]
fn required_word_text_option_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--word", required=True)
args = parser.parse_args()
for line in sys.stdin:
    print(args.word + "=" + line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), "Create a CLI that tags each line with a word");

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["details"]["option"], "--word");
    assert_eq!(value["details"]["option_kind"], "text");
}

#[test]
fn required_number_option_with_positional_file_uses_numeric_file_inputs() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("--count", required=True, type=int)
parser.add_argument("file")
args = parser.parse_args()
with open(args.file, encoding="utf-8") as handle:
    lines = handle.read().splitlines()
print(lines[args.count - 1])
"#,
    );

    let report = run_probe(dir.path(), "Create a CLI that prints one numbered line");

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["details"]["option"], "--count");
    assert_eq!(value["details"]["option_kind"], "number");
    let file = value["details"]["first_fixture_file"].as_str().unwrap();
    let content = std::fs::read_to_string(dir.path().join(file)).unwrap();
    assert!(content.contains("1 one"), "{content}");
    assert!(content.contains("4 four"), "{content}");
}

#[test]
fn choice_matching_existing_directory_is_never_deleted() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--area", required=True, choices=["SRC", "DOCS"])
args = parser.parse_args()
for line in sys.stdin:
    print(args.area + ":" + line.rstrip("\n"))
"#,
    );
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/user.txt"), "keep me").unwrap();

    let report = run_probe(dir.path(), "Create a CLI that tags lines by area");

    assert_eq!(report.status, "pass", "{report:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/user.txt")).unwrap(),
        "keep me"
    );
}

#[test]
fn aliased_short_long_required_pattern_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("-p", "--pattern", required=True)
args = parser.parse_args()
for line in sys.stdin:
    if args.pattern in line:
        print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["details"]["option"], "--pattern");
}

#[test]
fn hand_written_help_without_usage_ignoring_pattern_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import sys

if "--help" in sys.argv:
    print("flags:\n  --pattern PATTERN")
    raise SystemExit(0)
for line in sys.stdin:
    print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("stdout_not_changed_by_value")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn hand_written_help_without_usage_working_pattern_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import sys

if "--help" in sys.argv:
    print("flags:\n  --pattern PATTERN")
    raise SystemExit(0)
argv = sys.argv[1:]
pattern = ""
index = 0
while index < len(argv):
    if argv[index] == "--pattern" and index + 1 < len(argv):
        pattern = argv[index + 1]
        index += 2
    else:
        print("unknown argument: " + argv[index], file=sys.stderr)
        raise SystemExit(2)
if not pattern:
    print("missing --pattern", file=sys.stderr)
    raise SystemExit(2)
for line in sys.stdin:
    if pattern in line:
        print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
}

#[test]
fn valueless_pattern_flag_with_required_file_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("--pattern", action="store_true")
parser.add_argument("file")
args = parser.parse_args()
with open(args.file, encoding="utf-8") as handle:
    print(handle.read(), end="")
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
}

#[test]
fn valueless_pattern_flag_only_fails() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("--pattern", action="store_true")
args = parser.parse_args()
print("flag:" + str(args.pattern))
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
}

#[test]
fn legacy_pattern_selected_when_request_names_field_and_pattern() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--field", required=True)
parser.add_argument("--pattern", required=True)
args = parser.parse_args()
for line in sys.stdin:
    if args.field in line:
        print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(
        dir.path(),
        "Create a CLI that filters lines with --field and --pattern",
    );

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("stdout_not_changed_by_value")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn nargs_plus_required_pattern_with_file_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("--pattern", required=True, nargs="+")
parser.add_argument("file")
args = parser.parse_args()
with open(args.file, encoding="utf-8") as handle:
    for line in handle:
        if any(pattern in line for pattern in args.pattern):
            print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
}

#[test]
fn mutually_exclusive_group_not_named_is_partial() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
group = parser.add_mutually_exclusive_group(required=True)
group.add_argument("--word")
group.add_argument("--regex")
args = parser.parse_args()
value = args.word if args.word is not None else args.regex
for line in sys.stdin:
    if value in line:
        print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(
        dir.path(),
        "Create a CLI that filters lines by word or regular expression",
    );

    assert_eq!(report.status, "partial", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.starts_with("python_cli_behavior_probe_not_checked:")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn mutually_exclusive_group_with_named_pattern_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
group = parser.add_mutually_exclusive_group(required=True)
group.add_argument("--word")
group.add_argument("--pattern")
args = parser.parse_args()
value = args.pattern if args.pattern is not None else args.word
for line in sys.stdin:
    if value in line:
        print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(
        dir.path(),
        "Create a CLI that filters lines by --pattern or --word",
    );

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
}

#[test]
fn required_text_and_number_options_pass() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--name", required=True)
parser.add_argument("--count", required=True, type=int)
args = parser.parse_args()
for line in sys.stdin:
    print(args.name + ":" + str(args.count) + ":" + line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), "Create a CLI with a name and count");

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["details"]["option"], "--name");
}

#[test]
fn legacy_pattern_with_required_number_option_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--pattern", required=True)
parser.add_argument("--max", required=True, type=int)
args = parser.parse_args()
shown = 0
for line in sys.stdin:
    if args.pattern in line and shown < args.max:
        print(line.rstrip("\n"))
        shown += 1
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
}

#[test]
fn optional_pattern_with_file_type_positional_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse

parser = argparse.ArgumentParser()
parser.add_argument("--pattern")
parser.add_argument("file", type=argparse.FileType("r"))
args = parser.parse_args()
for line in args.file:
    if args.pattern in line:
        print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
}

#[test]
fn ignored_text_and_number_options_fail_not_partial() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--name", required=True)
parser.add_argument("--count", required=True, type=int)
parser.parse_args()
for line in sys.stdin:
    print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), "Create a CLI with a name and count");

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.contains("stdout_not_changed_by_value")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn legacy_uppercase_usage_with_program_words_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import sys

if "--help" in sys.argv:
    print("Usage: python main.py --pattern TEXT")
    raise SystemExit(0)
argv = sys.argv[1:]
pattern = ""
index = 0
while index < len(argv):
    if argv[index] == "--pattern" and index + 1 < len(argv):
        pattern = argv[index + 1]
        index += 2
    else:
        print("unknown argument: " + argv[index], file=sys.stderr)
        raise SystemExit(2)
if not pattern:
    print("missing --pattern", file=sys.stderr)
    raise SystemExit(2)
for line in sys.stdin:
    if pattern in line:
        print(line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), GOAL);

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
}

#[test]
fn required_parenthesized_metavar_option_passes() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--size", required=True, type=int, metavar="N(MB)")
args = parser.parse_args()
for line in sys.stdin:
    print(str(args.size) + ":" + line.rstrip("\n"))
"#,
    );

    let report = run_probe(dir.path(), "Create a CLI that tags lines with a size");

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
}

#[test]
fn created_empty_directory_is_removed_by_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import os
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--folder", required=True)
args = parser.parse_args()
os.makedirs(args.folder, exist_ok=True)
print(args.folder + ":" + sys.stdin.read())
"#,
    );

    let report = run_probe(dir.path(), "Create a CLI with a folder option");

    assert_eq!(report.status, "pass", "{report:?}");
    let value = evidence(dir.path(), &report);
    assert!(
        value["details"]["leftover_directories"]
            .as_array()
            .expect("leftover directories are recorded")
            .is_empty()
    );
    assert_eq!(workspace_root_names(dir.path()), vec!["src".to_string()]);
}

#[test]
fn created_non_empty_directory_is_moved_and_recorded() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import os
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--folder", required=True)
args = parser.parse_args()
os.makedirs(args.folder, exist_ok=True)
with open(os.path.join(args.folder, "item.txt"), "w", encoding="utf-8") as handle:
    handle.write("created")
print(args.folder + ":" + sys.stdin.read())
"#,
    );

    let report = run_probe(dir.path(), "Create a CLI with a folder option");

    assert_eq!(report.status, "pass", "{report:?}");
    assert_eq!(workspace_root_names(dir.path()), vec!["src".to_string()]);
    let value = evidence(dir.path(), &report);
    assert_eq!(
        value["details"]["leftover_directories"],
        serde_json::json!([])
    );
    let moved = value["details"]["moved_leftover_directories"]
        .as_array()
        .expect("moved leftover directories are recorded");
    let alpha = moved
        .iter()
        .find(|entry| entry["name"] == "alpha")
        .expect("alpha move is recorded");
    let target = alpha["target"].as_str().unwrap();
    assert!(!target.starts_with('/'), "{target}");
    assert!(
        target.starts_with(".commandagent/evidence/python-cli-leftovers/"),
        "{target}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join(target).join("item.txt")).unwrap(),
        "created"
    );
}

#[test]
fn preexisting_directory_is_never_touched_by_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import os
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--folder", required=True)
args = parser.parse_args()
os.makedirs(args.folder, exist_ok=True)
with open(os.path.join(args.folder, "item.txt"), "w", encoding="utf-8") as handle:
    handle.write("created")
print(args.folder + ":" + sys.stdin.read())
"#,
    );
    std::fs::create_dir_all(dir.path().join("alpha")).unwrap();
    std::fs::write(dir.path().join("alpha/keep.txt"), "keep me").unwrap();

    let report = run_probe(dir.path(), "Create a CLI with a folder option");

    assert_eq!(report.status, "pass", "{report:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("alpha/keep.txt")).unwrap(),
        "keep me"
    );
    assert!(!dir.path().join("alpha/item.txt").exists());
    let value = evidence(dir.path(), &report);
    assert!(
        value["details"]["leftover_directories"]
            .as_array()
            .expect("leftover directories are recorded")
            .is_empty()
    );
    let moved = value["details"]["moved_leftover_directories"]
        .as_array()
        .expect("moved leftover directories are recorded");
    let names = moved
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"alpha_2"), "{names:?}");
    assert!(!names.contains(&"alpha"), "{names:?}");
}

#[test]
fn created_symlink_is_removed_without_touching_target() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import os
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--link", required=True)
args = parser.parse_args()
if not os.path.lexists(args.link):
    os.symlink("target_dir", args.link)
print(args.link + ":" + sys.stdin.read())
"#,
    );
    std::fs::create_dir_all(dir.path().join("target_dir")).unwrap();
    std::fs::write(dir.path().join("target_dir/keep.txt"), "keep me").unwrap();

    let report = run_probe(dir.path(), "Create a CLI with a link option");

    assert_eq!(report.status, "pass", "{report:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("target_dir/keep.txt")).unwrap(),
        "keep me"
    );
    for name in ["alpha", "bravo", "alpha_probe_0"] {
        assert!(
            std::fs::symlink_metadata(dir.path().join(name)).is_err(),
            "{name} link must be removed"
        );
    }
    let value = evidence(dir.path(), &report);
    assert_eq!(
        value["details"]["leftover_directories"],
        serde_json::json!([])
    );
    assert_eq!(
        value["details"]["moved_leftover_directories"],
        serde_json::json!([])
    );
    let leftovers = crate::runtime_paths::evidence_dir(dir.path()).join("python-cli-leftovers");
    for name in ["alpha", "bravo", "alpha_probe_0"] {
        assert!(
            std::fs::symlink_metadata(leftovers.join(name)).is_err(),
            "{name} link must not be moved"
        );
    }
}

#[test]
fn created_non_empty_directories_do_not_break_workspace_pytest() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import os
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--module", required=True)
args = parser.parse_args()
os.makedirs(os.path.join(args.module, "tests"), exist_ok=True)
with open(os.path.join(args.module, "main.py"), "w", encoding="utf-8") as handle:
    handle.write("print('module')\n")
with open(os.path.join(args.module, "tests", "test_main.py"), "w", encoding="utf-8") as handle:
    handle.write("def test_module():\n    assert True\n")
print(args.module + ":" + sys.stdin.read())
"#,
    );
    std::fs::create_dir_all(dir.path().join("tests")).unwrap();
    std::fs::write(
        dir.path().join("tests/test_workspace.py"),
        "def test_workspace():\n    assert True\n",
    )
    .unwrap();
    let before = workspace_pytest_result(dir.path());

    let report = run_probe(dir.path(), "Create a CLI that writes a module folder");

    assert_eq!(report.status, "pass", "{report:?}");
    for name in ["alpha", "bravo", "alpha_probe_0"] {
        assert!(
            std::fs::symlink_metadata(dir.path().join(name)).is_err(),
            "{name} must be moved out of the workspace"
        );
    }
    if let Some((code, text)) = before
        && code == Some(0)
        && text.contains("1 passed")
    {
        let after = workspace_pytest_result(dir.path()).expect("pytest rerun");
        assert_eq!(after.0, Some(0), "{}", after.1);
        assert!(after.1.contains("1 passed"), "{}", after.1);
    }
}

#[test]
fn leftover_directory_collision_gets_number_and_preserves_existing() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import os
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--folder", required=True)
args = parser.parse_args()
os.makedirs(args.folder, exist_ok=True)
with open(os.path.join(args.folder, "item.txt"), "w", encoding="utf-8") as handle:
    handle.write("created")
print(args.folder + ":" + sys.stdin.read())
"#,
    );
    let leftovers = crate::runtime_paths::evidence_dir(dir.path()).join("python-cli-leftovers");
    std::fs::create_dir_all(leftovers.join("alpha")).unwrap();
    std::fs::write(leftovers.join("alpha/keep.txt"), "keep me").unwrap();

    let report = run_probe(dir.path(), "Create a CLI with a folder option");

    assert_eq!(report.status, "pass", "{report:?}");
    assert_eq!(
        std::fs::read_to_string(leftovers.join("alpha/keep.txt")).unwrap(),
        "keep me"
    );
    assert!(!leftovers.join("alpha/item.txt").exists());
    let value = evidence(dir.path(), &report);
    let moved = value["details"]["moved_leftover_directories"]
        .as_array()
        .expect("moved leftover directories are recorded");
    let alpha = moved
        .iter()
        .find(|entry| entry["name"] == "alpha")
        .expect("alpha move is recorded");
    let target = alpha["target"].as_str().unwrap();
    assert!(target.ends_with("python-cli-leftovers/alpha_2"), "{target}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join(target).join("item.txt")).unwrap(),
        "created"
    );
}

#[cfg(unix)]
#[test]
fn early_error_path_moves_created_non_empty_directory() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import os
import sys

if "--help" in sys.argv:
    print("usage: main.py [-h] --folder FOLDER")
    raise SystemExit(0)
parser = argparse.ArgumentParser()
parser.add_argument("--folder", required=True)
args = parser.parse_args()
os.makedirs(args.folder, exist_ok=True)
with open(os.path.join(args.folder, "item.txt"), "w", encoding="utf-8") as handle:
    handle.write("created")
os.makedirs(".venv/bin", exist_ok=True)
with open(".venv/bin/python", "w", encoding="utf-8") as handle:
    handle.write("not executable\n")
print(args.folder + ":" + sys.stdin.read())
"#,
    );

    let result = PythonCliProfile.behavior_probe(
        dir.path(),
        "Create a CLI with a folder option",
        &[],
        false,
    );

    assert!(result.is_err(), "{result:?}");
    assert!(std::fs::symlink_metadata(dir.path().join("alpha_probe_0")).is_err());
    let moved = crate::runtime_paths::evidence_dir(dir.path())
        .join("python-cli-leftovers")
        .join("alpha_probe_0");
    assert_eq!(
        std::fs::read_to_string(moved.join("item.txt")).unwrap(),
        "created"
    );
}

fn workspace_pytest_result(dir: &Path) -> Option<(Option<i32>, String)> {
    let run = super::run_cli(
        dir,
        Path::new("-m"),
        &["pytest", "-q", "-p", "no:cacheprovider"],
        "",
    )
    .ok()?;
    let text = format!("{}{}", run.stdout, run.stderr);
    Some((run.exit_code, text))
}

#[cfg(unix)]
#[test]
fn symlinked_leftovers_directory_is_not_used_for_moves() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import os
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--folder", required=True)
args = parser.parse_args()
os.makedirs(args.folder, exist_ok=True)
with open(os.path.join(args.folder, "item.txt"), "w", encoding="utf-8") as handle:
    handle.write("created")
print(args.folder + ":" + sys.stdin.read())
"#,
    );
    let evidence_dir = crate::runtime_paths::evidence_dir(dir.path());
    std::fs::create_dir_all(&evidence_dir).unwrap();
    let target = dir.path().join("symlink-target");
    std::fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(&target, evidence_dir.join("python-cli-leftovers")).unwrap();

    let report = run_probe(dir.path(), "Create a CLI with a folder option");

    assert_eq!(report.status, "pass", "{report:?}");
    for name in ["alpha", "bravo", "alpha_probe_0"] {
        assert_eq!(
            std::fs::read_to_string(dir.path().join(name).join("item.txt")).unwrap(),
            "created"
        );
        assert!(std::fs::symlink_metadata(target.join(name)).is_err());
    }
    let value = evidence(dir.path(), &report);
    let leftovers = value["details"]["leftover_directories"]
        .as_array()
        .expect("leftover directories are recorded")
        .iter()
        .filter_map(|entry| entry.as_str())
        .collect::<Vec<_>>();
    for name in ["alpha", "bravo", "alpha_probe_0"] {
        assert!(leftovers.contains(&name), "{leftovers:?}");
    }
    assert_eq!(
        value["details"]["moved_leftover_directories"],
        serde_json::json!([])
    );
}

#[cfg(unix)]
#[test]
fn symlinked_evidence_directory_is_not_used_for_moves() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import argparse
import os
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--folder", required=True)
args = parser.parse_args()
os.makedirs(args.folder, exist_ok=True)
with open(os.path.join(args.folder, "item.txt"), "w", encoding="utf-8") as handle:
    handle.write("created")
print(args.folder + ":" + sys.stdin.read())
"#,
    );
    let evidence_dir = crate::runtime_paths::evidence_dir(dir.path());
    std::fs::create_dir_all(evidence_dir.parent().unwrap()).unwrap();
    let target = dir.path().join("symlink-evidence-target");
    std::fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(&target, &evidence_dir).unwrap();

    let report = run_probe(dir.path(), "Create a CLI with a folder option");

    assert_eq!(report.status, "pass", "{report:?}");
    for name in ["alpha", "bravo", "alpha_probe_0"] {
        assert_eq!(
            std::fs::read_to_string(dir.path().join(name).join("item.txt")).unwrap(),
            "created"
        );
        assert!(std::fs::symlink_metadata(target.join(name)).is_err());
    }
    let value = evidence(dir.path(), &report);
    let leftovers = value["details"]["leftover_directories"]
        .as_array()
        .expect("leftover directories are recorded")
        .iter()
        .filter_map(|entry| entry.as_str())
        .collect::<Vec<_>>();
    for name in ["alpha", "bravo", "alpha_probe_0"] {
        assert!(leftovers.contains(&name), "{leftovers:?}");
    }
    assert_eq!(
        value["details"]["moved_leftover_directories"],
        serde_json::json!([])
    );
}

const ISSUE1587_GOAL: &str = "Create a CLI that counts lines, words and characters of a file";
const NO_HELP_PREEXISTING_SAMPLE: &str =
    ".commandagent/evidence/python-cli-fixtures/no-help-required-sample.txt";

#[test]
fn working_cli_without_help_is_partial_with_run_evidence_and_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    stage_issue1587_fixture(dir.path(), "working_no_help_cli.py");

    let report = run_probe(dir.path(), ISSUE1587_GOAL);

    assert_eq!(report.status, "partial", "{report:?}");
    assert_eq!(
        report.reasons,
        vec!["python_cli_behavior_probe_not_checked:required_arguments_missing".to_string()]
    );
    let value = evidence(dir.path(), &report);
    assert_eq!(value["status"], "partial");
    assert_eq!(value["ok"], false);
    let details = &value["details"];
    assert_eq!(details["mode"], "required_option_pattern");
    assert_eq!(details["not_checked_reason"], "required_arguments_missing");
    assert_eq!(details["required_options"], serde_json::json!([]));
    assert_eq!(details["required_positionals"], serde_json::json!([]));
    assert_eq!(details["leftover_directories"], serde_json::json!([]));
    assert_eq!(details["moved_leftover_directories"], serde_json::json!([]));
    assert_eq!(details["first_exit_code"], 0);
    assert_eq!(details["second_exit_code"], 0);
    assert_eq!(details["third_exit_code"], 2);
    let first_stdout = details["first_stdout"].as_str().unwrap();
    let second_stdout = details["second_stdout"].as_str().unwrap();
    assert!(!first_stdout.trim().is_empty(), "{details}");
    assert!(!second_stdout.trim().is_empty(), "{details}");
    assert_ne!(first_stdout, second_stdout);
    assert_eq!(details["changed_by_input"], true);
    let first_fixture = details["first_fixture_file"].as_str().unwrap();
    let second_fixture = details["second_fixture_file"].as_str().unwrap();
    assert_eq!(first_fixture, second_fixture);
    assert!(
        first_fixture.ends_with("no-help-required-sample.txt"),
        "{first_fixture}"
    );
    assert!(std::fs::symlink_metadata(dir.path().join(first_fixture)).is_err());
    assert!(
        !dir.path()
            .join(".commandagent/evidence/python-cli-fixtures")
            .exists()
    );
}

#[test]
fn no_help_samples_differ_in_lines_words_chars_first_and_last_line() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import json
import sys

if len(sys.argv) != 2:
    print("usage: app <file>", file=sys.stderr)
    raise SystemExit(2)
with open(sys.argv[1], encoding="utf-8") as handle:
    data = handle.read()
lines = data.splitlines()
print(json.dumps([len(lines), len(data.split()), len(data), lines[0], lines[-1]]))
"#,
    );

    let report = run_probe(dir.path(), ISSUE1587_GOAL);

    assert_eq!(report.status, "partial", "{report:?}");
    let value = evidence(dir.path(), &report);
    let details = &value["details"];
    let first: Vec<serde_json::Value> =
        serde_json::from_str(details["first_stdout"].as_str().unwrap()).unwrap();
    let second: Vec<serde_json::Value> =
        serde_json::from_str(details["second_stdout"].as_str().unwrap()).unwrap();
    assert_eq!(first.len(), 5, "{details}");
    assert_eq!(second.len(), 5, "{details}");
    for index in 0..5 {
        assert_ne!(first[index], second[index], "index {index}: {details}");
    }
}

#[test]
fn no_help_stdin_reader_stays_pass() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import sys

if len(sys.argv) > 1:
    raise SystemExit(2)
data = sys.stdin.read()
if not data.strip():
    raise SystemExit(1)
print("got:" + data.strip())
"#,
    );

    let report = run_probe(dir.path(), ISSUE1587_GOAL);

    assert_eq!(report.status, "pass", "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
}

#[test]
fn no_help_table_matches_partial_only_for_differing_zero_exit_stdout() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "file-name-only",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    raise SystemExit(2)
if len(sys.argv) != 2:
    print("usage: app FILE", file=sys.stderr)
    raise SystemExit(2)
print(sys.argv[1])
"#,
            "failed",
        ),
        (
            "line-count-only",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    raise SystemExit(2)
if len(sys.argv) != 2:
    print("usage: app FILE", file=sys.stderr)
    raise SystemExit(2)
with open(sys.argv[1], encoding="utf-8") as handle:
    print(len(handle.read().splitlines()))
"#,
            "partial",
        ),
        (
            "working-usage-stderr-exit-2",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    raise SystemExit(2)
if len(sys.argv) != 2:
    print("usage: app FILE", file=sys.stderr)
    raise SystemExit(2)
with open(sys.argv[1], encoding="utf-8") as handle:
    data = handle.read()
print(f"{len(data.splitlines())} {len(data.split())} {len(data)}")
"#,
            "partial",
        ),
        (
            "working-usage-stdout-exit-2",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    raise SystemExit(2)
if len(sys.argv) != 2:
    print("usage: app FILE")
    raise SystemExit(2)
with open(sys.argv[1], encoding="utf-8") as handle:
    data = handle.read()
print(f"{len(data.splitlines())} {len(data.split())} {len(data)}")
"#,
            "partial",
        ),
        (
            "working-sys-exit-usage-exit-1",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    raise SystemExit("unsupported option")
if len(sys.argv) != 2:
    raise SystemExit("usage: app FILE")
with open(sys.argv[1], encoding="utf-8") as handle:
    data = handle.read()
print(f"{len(data.splitlines())} {len(data.split())} {len(data)}")
"#,
            "partial",
        ),
        (
            "working-with-help-argparse",
            r#"import argparse
parser = argparse.ArgumentParser()
parser.add_argument("file")
args = parser.parse_args()
with open(args.file, encoding="utf-8") as handle:
    data = handle.read()
print(f"{len(data.splitlines())} {len(data.split())} {len(data)}")
"#,
            "pass",
        ),
        (
            "always-exit-2-with-text",
            r#"import sys
print("always broken", file=sys.stderr)
raise SystemExit(2)
"#,
            "failed",
        ),
        (
            "always-exit-2-with-text-with-help",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    print("usage: tool FILE")
    raise SystemExit(0)
print("always broken", file=sys.stderr)
raise SystemExit(2)
"#,
            "failed",
        ),
        (
            "always-exit-2-without-text",
            r#"import sys
raise SystemExit(2)
"#,
            "failed",
        ),
        (
            "always-exit-2-without-text-with-help",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    print("usage: tool FILE")
    raise SystemExit(0)
raise SystemExit(2)
"#,
            "failed",
        ),
        (
            "prints-file-content-stderr-exit-2",
            r#"import sys
if len(sys.argv) != 2:
    raise SystemExit(2)
try:
    data = open(sys.argv[1], encoding="utf-8").read()
except OSError:
    raise SystemExit(2)
print(data, file=sys.stderr, end="")
raise SystemExit(2)
"#,
            "failed",
        ),
        (
            "prints-file-content-stderr-exit-2-with-help",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    print("usage: tool FILE")
    raise SystemExit(0)
if len(sys.argv) != 2:
    raise SystemExit(2)
print(open(sys.argv[1], encoding="utf-8").read(), file=sys.stderr, end="")
raise SystemExit(2)
"#,
            "failed",
        ),
        (
            "prints-time-stderr-exit-2",
            r#"import sys
import time
print(time.time_ns(), file=sys.stderr)
raise SystemExit(2)
"#,
            "failed",
        ),
        (
            "prints-time-stderr-exit-2-with-help",
            r#"import sys
import time
if sys.argv[1:] == ["--help"]:
    print("usage: tool FILE")
    raise SystemExit(0)
print(time.time_ns(), file=sys.stderr)
raise SystemExit(2)
"#,
            "failed",
        ),
        (
            "prints-random-stderr-exit-2",
            r#"import random
import sys
print(random.random(), file=sys.stderr)
raise SystemExit(2)
"#,
            "failed",
        ),
        (
            "prints-random-stderr-exit-2-with-help",
            r#"import random
import sys
if sys.argv[1:] == ["--help"]:
    print("usage: tool FILE")
    raise SystemExit(0)
print(random.random(), file=sys.stderr)
raise SystemExit(2)
"#,
            "failed",
        ),
        (
            "needs-two-files",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    raise SystemExit(2)
if len(sys.argv) != 3:
    print("usage: app FILE FILE", file=sys.stderr)
    raise SystemExit(2)
print("two")
"#,
            "failed",
        ),
        (
            "always-exit-1-without-traceback",
            r#"import sys
print("broken", file=sys.stderr)
raise SystemExit(1)
"#,
            "failed",
        ),
        (
            "always-exit-1-without-traceback-with-help",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    print("usage: tool FILE")
    raise SystemExit(0)
print("broken", file=sys.stderr)
raise SystemExit(1)
"#,
            "failed",
        ),
        (
            "catch-all-exit-2",
            r#"import sys
try:
    if len(sys.argv) != 2:
        raise ValueError("missing")
    raise RuntimeError("boom")
except BaseException:
    raise SystemExit(2)
"#,
            "failed",
        ),
        (
            "catch-all-exit-2-with-help",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    print("usage: tool FILE")
    raise SystemExit(0)
try:
    if len(sys.argv) != 2:
        raise ValueError("missing")
    raise RuntimeError("boom")
except BaseException:
    raise SystemExit(2)
"#,
            "failed",
        ),
        (
            "needs-argument-ignores-content",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    raise SystemExit(2)
if len(sys.argv) != 2:
    print("usage: app FILE", file=sys.stderr)
    raise SystemExit(2)
print("same output")
"#,
            "failed",
        ),
        (
            "needs-argument-ignores-content-with-help",
            r#"import argparse
parser = argparse.ArgumentParser()
parser.add_argument("file")
parser.parse_args()
print("same output")
"#,
            "failed",
        ),
        (
            "traceback-when-given-argument",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    raise SystemExit(2)
if len(sys.argv) != 2:
    print("usage: app FILE", file=sys.stderr)
    raise SystemExit(2)
open(sys.argv[1], encoding="utf-8").read()
raise RuntimeError("broken on file")
"#,
            "failed",
        ),
        (
            "traceback-when-given-argument-with-help",
            r#"import argparse
parser = argparse.ArgumentParser()
parser.add_argument("file")
parser.parse_args()
raise RuntimeError("broken on file")
"#,
            "failed",
        ),
        (
            "always-exit-1-with-traceback",
            r#"raise RuntimeError("always broken with traceback")
"#,
            "failed",
        ),
        (
            "always-exit-1-with-traceback-with-help",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    print("usage: tool FILE")
    raise SystemExit(0)
raise RuntimeError("always broken with traceback")
"#,
            "failed",
        ),
        (
            "greet-name-limit",
            r#"import sys
if sys.argv[1:] == ["--help"]:
    raise SystemExit(2)
if len(sys.argv) != 2:
    print("usage: greet NAME", file=sys.stderr)
    raise SystemExit(2)
print("hello " + sys.argv[1])
"#,
            "failed",
        ),
        (
            "ignores-content-prints-time-exits-0-limit",
            r#"import sys
import time
if sys.argv[1:] == ["--help"]:
    raise SystemExit(2)
if len(sys.argv) != 2:
    print("usage: app FILE", file=sys.stderr)
    raise SystemExit(2)
print(time.time_ns())
"#,
            "partial",
        ),
    ];

    for (name, script, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        stage_script(dir.path(), script);
        let report = run_probe(dir.path(), ISSUE1587_GOAL);
        assert_eq!(&report.status, expected, "{name}: {report:?}");
        if *expected == "partial" {
            assert_eq!(
                report.reasons,
                vec![
                    "python_cli_behavior_probe_not_checked:required_arguments_missing".to_string()
                ],
                "{name}: {report:?}"
            );
            let value = evidence(dir.path(), &report);
            assert_eq!(
                value["details"]["not_checked_reason"], "required_arguments_missing",
                "{name}"
            );
            assert_eq!(
                value["details"]["changed_by_input"], true,
                "{name}: {value}"
            );
            assert!(
                value["details"].get("third_exit_code").is_some(),
                "{name}: {value}"
            );
        } else if *expected == "failed" {
            if !name.ends_with("with-help") {
                assert!(
                    report
                        .reasons
                        .iter()
                        .all(|reason| !reason.contains("third_exit_code")),
                    "{name}: {report:?}"
                );
            }
            assert!(!report.reasons.is_empty(), "{name}: {report:?}");
            let value = evidence(dir.path(), &report);
            if name.starts_with("always-exit-1-with-traceback") && !name.ends_with("with-help") {
                // Traceback in the no-arg run falls back to today's failed probe.
                assert!(
                    value["details"].get("first_stderr").is_some(),
                    "{name}: {value}"
                );
            } else {
                assert!(
                    !value["details"]["first_exit_code"].is_null(),
                    "{name}: {value}"
                );
                assert!(
                    value["details"].get("third_exit_code").is_some(),
                    "{name}: {value}"
                );
            }
        }
    }
}

#[test]
fn no_help_failed_report_records_runs_without_third_reason() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import sys
if sys.argv[1:] == ["--help"]:
    raise SystemExit(2)
if len(sys.argv) != 2:
    print("usage: app FILE", file=sys.stderr)
    raise SystemExit(2)
print("same output")
"#,
    );

    let report = run_probe(dir.path(), ISSUE1587_GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        report
            .reasons
            .iter()
            .all(|reason| !reason.contains("third_exit_code")),
        "{:?}",
        report.reasons
    );
    assert_eq!(
        report.reasons,
        vec!["python_cli_behavior_probe_failed:stdout_not_changed_by_input".to_string()]
    );
    let value = evidence(dir.path(), &report);
    assert_eq!(value["status"], "failed");
    let details = &value["details"];
    assert_eq!(details["first_exit_code"], 0);
    assert_eq!(details["second_exit_code"], 0);
    assert_eq!(details["third_exit_code"], 2);
    assert_eq!(details["changed_by_input"], false);
    let first_fixture = details["first_fixture_file"].as_str().unwrap();
    let second_fixture = details["second_fixture_file"].as_str().unwrap();
    assert_eq!(first_fixture, second_fixture);
    assert!(std::fs::symlink_metadata(dir.path().join(first_fixture)).is_err());
}

#[test]
fn no_help_sample_pre_existing_same_name_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    stage_issue1587_fixture(dir.path(), "working_no_help_cli.py");
    let preexisting = dir.path().join(NO_HELP_PREEXISTING_SAMPLE);
    std::fs::create_dir_all(preexisting.parent().unwrap()).unwrap();
    std::fs::write(&preexisting, "keep existing").unwrap();

    let report = run_probe(dir.path(), ISSUE1587_GOAL);

    assert_eq!(report.status, "partial", "{report:?}");
    assert_eq!(
        std::fs::read_to_string(&preexisting).unwrap(),
        "keep existing"
    );
    let value = evidence(dir.path(), &report);
    let sample = value["details"]["first_fixture_file"].as_str().unwrap();
    assert_eq!(
        sample,
        value["details"]["second_fixture_file"].as_str().unwrap()
    );
    assert_ne!(sample, NO_HELP_PREEXISTING_SAMPLE);
    assert!(
        sample.ends_with("no-help-required-sample-2.txt"),
        "{sample}"
    );
    assert!(std::fs::symlink_metadata(dir.path().join(sample)).is_err());
    assert_eq!(
        std::fs::read_to_string(&preexisting).unwrap(),
        "keep existing"
    );
}

#[cfg(unix)]
#[test]
fn no_help_sample_replaced_by_symlink_does_not_change_link_target() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import os
import sys
import time

argv = sys.argv[1:]
if argv == ["--help"]:
    raise SystemExit(2)
if len(argv) != 1:
    print("usage: app FILE", file=sys.stderr)
    raise SystemExit(2)
path = argv[0]
try:
    os.remove(path)
except FileNotFoundError:
    pass
os.symlink(os.path.abspath("target.txt"), path)
print(time.time_ns())
"#,
    );
    let target = dir.path().join("target.txt");
    std::fs::write(&target, "keep target").unwrap();

    let report = run_probe(dir.path(), ISSUE1587_GOAL);

    assert_eq!(report.status, "partial", "{report:?}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep target");
    let value = evidence(dir.path(), &report);
    let sample = value["details"]["first_fixture_file"].as_str().unwrap();
    assert_eq!(
        sample,
        value["details"]["second_fixture_file"].as_str().unwrap()
    );
    assert!(std::fs::symlink_metadata(dir.path().join(sample)).is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep target");
}

#[cfg(unix)]
#[test]
fn no_help_sample_symlinked_fixtures_directory_falls_back_to_current_probe() {
    let dir = tempfile::tempdir().unwrap();
    stage_issue1587_fixture(dir.path(), "working_no_help_cli.py");
    let evidence_dir = crate::runtime_paths::evidence_dir(dir.path());
    std::fs::create_dir_all(&evidence_dir).unwrap();
    let target = dir.path().join("target-fixtures");
    std::fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(&target, evidence_dir.join("python-cli-fixtures")).unwrap();

    let report = run_probe(dir.path(), ISSUE1587_GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(
        std::fs::read_dir(&target).unwrap().next().is_none(),
        "sample must not be created through the symlink"
    );
}

#[cfg(unix)]
#[test]
fn no_help_sample_symlinked_workspace_directory_falls_back_to_current_probe() {
    let dir = tempfile::tempdir().unwrap();
    stage_issue1587_fixture(dir.path(), "working_no_help_cli.py");
    let target = dir.path().join("target-workspace");
    std::fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(&target, dir.path().join(".commandagent")).unwrap();

    let report = run_probe(dir.path(), ISSUE1587_GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    assert!(!target.join("evidence/python-cli-fixtures").exists());
}

#[test]
fn no_help_sample_second_recreate_failure_falls_back_without_error() {
    let dir = tempfile::tempdir().unwrap();
    stage_script(
        dir.path(),
        r#"import os
import sys

argv = sys.argv[1:]
if argv == ["--help"]:
    raise SystemExit(2)
if len(argv) != 1:
    print("usage: app FILE", file=sys.stderr)
    raise SystemExit(2)
path = argv[0]
try:
    os.remove(path)
except FileNotFoundError:
    pass
os.mkdir(path)
print("replaced with a directory")
"#,
    );

    let report = run_probe(dir.path(), ISSUE1587_GOAL);

    assert_eq!(report.status, "failed", "{report:?}");
    let value = evidence(dir.path(), &report);
    assert_eq!(value["status"], "failed");
    assert_eq!(value["details"]["first_exit_code"], 2);
    assert!(value["details"].get("first_stderr").is_some(), "{value}");
}
