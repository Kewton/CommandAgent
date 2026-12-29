use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::json;

use crate::bounded_process::{self, BoundedProcessOutcomeKind};
use crate::eval_events;
use crate::minimal_loop::build_verifier::{
    BuildVerifierRequirement, CompileError, FullCommandOutput,
};
use crate::minimal_loop::dependency_setup::{
    self, NodeDependencySetupAuthority, NodeDependencySetupRequirement,
};
use crate::minimal_loop::verifier_env;
use crate::planner::profile::{
    DomainProfile, ProfileBehaviorProbeReport, ProfileBuildOracle, ProfileDeterministicStepPlan,
    ProfileQualityExpectations, ProfileSnapshot, profile_failure,
};
use crate::planner::ultra_plan::UltraPlan;
use crate::planner::verify::{
    NormalizedVerifyCommand, VerificationReport, normalize_verify_command,
};

pub mod argv_probe;
mod csv_value_binding;
#[cfg(test)]
mod csv_value_binding_tests;
mod entry_cardinality;
pub mod entry_identity;
mod entrypoint_mode;
pub(crate) mod failure_detail;
pub mod help_binding;
pub(crate) mod launch_form;
pub mod manifest;
pub mod program_location;
pub(crate) mod readme_verify;
mod required_option_probe;
#[cfg(test)]
mod required_option_probe_tests;
mod required_option_values;
pub mod runtime;

pub(crate) const COMPILE_COMMAND: &str = "python3 -m compileall -q src";
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

pub struct PythonCliProfile;

impl DomainProfile for PythonCliProfile {
    fn id(&self) -> &'static str {
        crate::planner::profile_descriptor::PYTHON_CLI_PROFILE_ID
    }

    fn matches(&self, profile: &str) -> bool {
        matches!(
            crate::planner::profile::canonical_profile_name(profile).as_str(),
            crate::planner::profile_descriptor::PYTHON_CLI_PROFILE_ID
        )
    }

    fn expected_scaffold_paths(&self, root: &Path, goal: &str) -> Vec<String> {
        crate::planner::python_cli_plan_synthesis::phase_expected_paths(root, goal)
            .unwrap_or_else(|| scaffold_paths(root, Some(goal)))
    }

    fn setup_scaffold_paths(&self, root: &Path) -> Vec<String> {
        scaffold_paths(root, None)
    }

    fn before_phase(&self, root: &Path) -> anyhow::Result<ProfileSnapshot> {
        let packages = program_location::existing_src_packages(root);
        if let [package] = packages.as_slice() {
            let _ = write_absent(
                root,
                &root.join("pyproject.toml"),
                &canonical_pyproject(package),
            )?;
        }
        Ok(ProfileSnapshot::None)
    }

    fn complete_scaffold(
        &self,
        root: &Path,
        missing_paths: &[String],
    ) -> anyhow::Result<Vec<String>> {
        complete_scaffold(root, missing_paths)
    }

    fn has_behavior_oracle(&self) -> bool {
        true
    }

    fn verify_final(&self, root: &Path, goal: &str) -> VerificationReport {
        let invariant = verify_invariant_contract(root, Some(goal));
        if !invariant.is_pass() {
            return invariant;
        }
        if let Some(failure) = entry_cardinality::check(root, Some(goal)) {
            return failure;
        }
        compile_report(root)
    }

    fn verify_invariant(
        &self,
        root: &Path,
        goal: &str,
        _snapshot: &ProfileSnapshot,
    ) -> VerificationReport {
        verify_invariant_contract(root, Some(goal))
    }

    fn guidance(&self, goal: &str) -> Option<String> {
        let entrypoint = program_location::explicit_goal_package(goal)
            .map(|package| format!("src/{package}/main.py"))
            .unwrap_or_else(|| "src/<package>/main.py".to_string());
        let mut guidance = format!(
            "For the python-cli profile, create one small Python CLI package with pyproject.toml and {entrypoint}. Derive the package from an explicit requested .py filename; otherwise preserve the existing project identity or use app. Do not create a second default package. Keep deterministic verification separate from dependency setup. The CLI must read stdin or args and print non-empty output that changes when input changes.",
        );
        if let Some(implementation_only) =
            crate::planner::python_cli_plan_synthesis::implementation_only_guidance(goal)
        {
            guidance.push(' ');
            guidance.push_str(implementation_only);
        }
        Some(guidance)
    }

    fn deterministic_step_plan(
        &self,
        phase_prompt: &str,
        root: &Path,
        goal: &str,
    ) -> Option<ProfileDeterministicStepPlan> {
        crate::planner::python_cli_plan_synthesis::deterministic_step_plan(phase_prompt, root, goal)
    }

    fn preset_ultra_plan(&self, goal: &str, style: &str, intent: &str) -> Option<UltraPlan> {
        manifest::preset_ultra_plan(goal, style, intent)
    }

    fn runtime_contract(&self, _intent: &str, _goal: &str) -> String {
        "- Preserve pyproject.toml and src/<package>/main.py.\n\
- Keep dependency setup separate from deterministic verification.\n\
- Verify syntax with python3 -m compileall -q src.\n\
- The CLI must exit 0 and print non-empty output that changes when stdin or args change."
            .to_string()
    }

    fn generation_rules(&self, _intent: &str) -> Option<&'static str> {
        Some(
            "- Profile python-cli: create pyproject.toml plus exactly one src/<package>/main.py. Derive <package> from an explicit requested .py filename; otherwise preserve the existing project identity or use app. Never create a second fallback package. Prefer stdlib-only code unless dependencies are explicitly required. Use python3 -m compileall -q src for verification. Do not put pip install in verify commands; dependency setup belongs in setup phases only. The CLI should read stdin or argv and print changed output for changed input.\n",
        )
    }

    fn quality_expectations(&self, root: &Path, goal: &str) -> ProfileQualityExpectations {
        if let Some(expectations) =
            crate::planner::python_cli_plan_synthesis::phase_quality_expectations(root, goal)
        {
            return expectations;
        }
        ProfileQualityExpectations {
            required_artifacts: scaffold_paths(root, Some(goal)),
            preferred_verify: vec![COMPILE_COMMAND.to_string()],
            forbidden_verify: vec!["pip install".to_string(), "python -m venv".to_string()],
            dependency_order_hint: Some(
                "Create pyproject.toml and src/<package>/main.py before python3 -m compileall -q src"
                    .to_string(),
            ),
        }
    }

    fn deterministic_repair(
        &self,
        root: &Path,
        goal: &str,
        _report: &VerificationReport,
    ) -> anyhow::Result<bool> {
        if !compile_report(root).is_pass() {
            return Ok(false);
        }
        make_entrypoint_executable(root, Some(goal))
    }

    fn deterministic_repair_preserves_content(&self) -> bool {
        true
    }

    fn post_step_repair(&self, root: &Path, goal: &str) -> anyhow::Result<bool> {
        make_entrypoint_executable(root, Some(goal))
    }

    fn build_oracle(&self, command: &str) -> Option<ProfileBuildOracle> {
        let normalized = command.split_whitespace().collect::<Vec<_>>().join(" ");
        let lower = normalized.to_ascii_lowercase();
        let recognized = lower == COMPILE_COMMAND
            || lower.starts_with("python -m compileall ")
            || lower.starts_with("python3 -m compileall ")
            || lower.starts_with("python -m py_compile ")
            || lower.starts_with("python3 -m py_compile ");
        recognized.then(|| ProfileBuildOracle {
            command: normalized,
            profile: Some(self.id().to_string()),
            requires_dependency_setup: true,
        })
    }

    fn dependency_ready(&self, root: &Path, _command: &str) -> bool {
        dependency_setup::python_cli_dependencies_ready(root)
    }

    fn dependency_missing_reason(&self, root: &Path, _command: &str) -> String {
        dependency_setup::python_cli_dependencies_missing_reason(root)
    }

    fn dependency_setup_requirement(
        &self,
        root: &Path,
        requirement: &BuildVerifierRequirement,
        setup_authority: NodeDependencySetupAuthority,
    ) -> Option<NodeDependencySetupRequirement> {
        Some(dependency_setup::requirement_for_python_cli_dependencies(
            root,
            requirement.profile.as_deref(),
            &requirement.reason,
            setup_authority,
        ))
    }

    fn dependency_missing_output(&self, output: &str) -> bool {
        let lower = output.to_ascii_lowercase();
        lower.contains("modulenotfounderror")
            || lower.contains("no module named")
            || lower.contains("command not found")
    }

    fn parse_compile_errors(&self, output: &FullCommandOutput) -> Vec<CompileError> {
        parse_python_compile_errors(output.as_str())
    }

    fn infer_required_capabilities(&self, _goal: &str) -> Vec<String> {
        vec!["input_output_contract".to_string()]
    }

    fn infer_required_evidence(
        &self,
        _goal: &str,
        _required_capabilities: &[String],
    ) -> Vec<String> {
        Vec::new()
    }

    fn infer_required_obligations(
        &self,
        _goal: &str,
        _required_capabilities: &[String],
    ) -> Vec<String> {
        vec!["implementation".to_string()]
    }

    fn completion_contract_required(&self, _goal: &str, required_capabilities: &[String]) -> bool {
        required_capabilities
            .iter()
            .any(|capability| capability == "input_output_contract")
    }

    fn behavior_probe(
        &self,
        root: &Path,
        goal: &str,
        _required_capabilities: &[String],
        offline: bool,
    ) -> anyhow::Result<ProfileBehaviorProbeReport> {
        if offline && dependency_setup::python_cli_declares_dependencies(root) {
            return write_behavior_report(
                root,
                "failed",
                vec!["python_cli_behavior_probe_blocked_offline_dependencies".to_string()],
                None,
            );
        }
        let Some(entrypoint) = entrypoint_path(root, Some(goal)) else {
            return write_behavior_report(
                root,
                "failed",
                vec!["python_cli_behavior_probe_failed:entrypoint_missing".to_string()],
                None,
            );
        };
        if goal_requests_csv_file_probe(goal) {
            return run_csv_file_behavior_probe(root, &entrypoint);
        }
        if let Some(report) = required_option_probe::probe(root, &entrypoint, goal)? {
            return Ok(report);
        }
        let first = run_cli(root, &entrypoint, &[], "anvil\n")?;
        let second = run_cli(root, &entrypoint, &[], "profile\n")?;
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
        if first.stdout.trim().is_empty() || second.stdout.trim().is_empty() {
            reasons.push("python_cli_behavior_probe_failed:stdout_empty".to_string());
        }
        if first.stdout == second.stdout {
            reasons
                .push("python_cli_behavior_probe_failed:stdout_not_changed_by_input".to_string());
        }
        let details = json!({
            "entrypoint": entrypoint.to_string_lossy(),
            "first_exit_code": first.exit_code,
            "second_exit_code": second.exit_code,
            "first_stdout": eval_events::body_snippet(&first.stdout),
            "second_stdout": eval_events::body_snippet(&second.stdout),
            "first_stderr": eval_events::body_tail_snippet(&first.stderr),
            "second_stderr": eval_events::body_tail_snippet(&second.stderr),
            "changed_by_input": first.stdout != second.stdout,
        });
        if reasons.is_empty() {
            write_behavior_report(root, "pass", Vec::new(), Some(details))
        } else {
            write_behavior_report(root, "failed", reasons, Some(details))
        }
    }
}

struct CsvProbeFixture {
    display_path: String,
    content: &'static str,
    expected_tokens: &'static [&'static str],
}

fn goal_requests_csv_file_probe(goal: &str) -> bool {
    let lower = goal.to_ascii_lowercase();
    lower.contains("csv")
        || goal.contains("CSV")
        || goal.contains("ＣＳＶ")
        || goal.contains("ファイル")
            && (goal.contains("合計")
                || goal.contains("平均")
                || goal.contains("最大")
                || goal.contains("最小")
                || goal.contains("数値"))
}

fn run_csv_file_behavior_probe(
    root: &Path,
    entrypoint: &Path,
) -> anyhow::Result<ProfileBehaviorProbeReport> {
    let fixtures = write_csv_probe_fixtures(root)?;
    let first = run_cli(root, entrypoint, &[fixtures[0].display_path.as_str()], "")?;
    let second = run_cli(root, entrypoint, &[fixtures[1].display_path.as_str()], "")?;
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
    if first.stdout.trim().is_empty() || second.stdout.trim().is_empty() {
        reasons.push("python_cli_behavior_probe_failed:stdout_empty".to_string());
    }
    if first.stdout == second.stdout {
        reasons.push("python_cli_behavior_probe_failed:stdout_not_changed_by_input".to_string());
    }
    for token in fixtures[0].expected_tokens {
        if !first.stdout.contains(token) {
            reasons.push(format!(
                "python_cli_behavior_probe_failed:first_stdout_missing_aggregate:{token}"
            ));
        }
    }
    for token in fixtures[1].expected_tokens {
        if !second.stdout.contains(token) {
            reasons.push(format!(
                "python_cli_behavior_probe_failed:second_stdout_missing_aggregate:{token}"
            ));
        }
    }
    if !contains_any_aggregate_label(&first.stdout) {
        reasons.push(
            "python_cli_behavior_probe_failed:first_stdout_missing_aggregate_label".to_string(),
        );
    }
    if !contains_any_aggregate_label(&second.stdout) {
        reasons.push(
            "python_cli_behavior_probe_failed:second_stdout_missing_aggregate_label".to_string(),
        );
    }
    let mut values_unbound = false;
    for (ordinal, fixture, run) in [
        ("first", &fixtures[0], &first),
        ("second", &fixtures[1], &second),
    ] {
        match csv_value_binding::bind(&run.stdout, fixture.content) {
            csv_value_binding::Binding::Bound => {}
            csv_value_binding::Binding::Mismatch(mismatches) => {
                reasons.extend(mismatches.into_iter().map(|mismatch| {
                    format!("python_cli_behavior_probe_failed:{ordinal}_stdout_value_mismatch:{mismatch}")
                }));
            }
            csv_value_binding::Binding::Unbound => values_unbound = true,
        }
    }
    let details = json!({
        "mode": "csv_file_arg",
        "entrypoint": entrypoint.to_string_lossy(),
        "first_fixture_csv": fixtures[0].display_path.clone(),
        "second_fixture_csv": fixtures[1].display_path.clone(),
        "first_fixture_content": fixtures[0].content,
        "second_fixture_content": fixtures[1].content,
        "first_expected_aggregate_tokens": fixtures[0].expected_tokens,
        "second_expected_aggregate_tokens": fixtures[1].expected_tokens,
        "first_exit_code": first.exit_code,
        "second_exit_code": second.exit_code,
        "first_stdout": eval_events::body_snippet(&first.stdout),
        "second_stdout": eval_events::body_snippet(&second.stdout),
        "first_stderr": eval_events::body_tail_snippet(&first.stderr),
        "second_stderr": eval_events::body_tail_snippet(&second.stderr),
        "changed_by_input": first.stdout != second.stdout,
        "argv_invocation": true,
    });
    if !reasons.is_empty() {
        write_behavior_report(root, "failed", reasons, Some(details))
    } else if values_unbound {
        write_behavior_report(
            root,
            "partial",
            vec!["python_cli_behavior_values_unbound".to_string()],
            Some(details),
        )
    } else {
        write_behavior_report(root, "pass", Vec::new(), Some(details))
    }
}

fn write_csv_probe_fixtures(root: &Path) -> anyhow::Result<Vec<CsvProbeFixture>> {
    let dir = crate::runtime_paths::evidence_dir(root).join("python-cli-fixtures");
    let specs = [
        (
            "input-a.csv",
            "name,score,count\nalpha,15,21\nbeta,40,33\ngamma,65,69\n",
            &[
                "score", "120", "40", "65", "15", "count", "123", "41", "69", "21",
            ][..],
        ),
        (
            "input-b.csv",
            "name,score,count\nalpha,34,27\nbeta,52,58\ngamma,91,86\n",
            &[
                "score", "177", "59", "91", "34", "count", "171", "57", "86", "27",
            ][..],
        ),
    ];
    let mut fixtures = Vec::with_capacity(specs.len());
    for (file_name, content, expected_tokens) in specs {
        let path = dir.join(file_name);
        let _ = crate::tools::host_write::write_file(
            root,
            &path,
            content.as_bytes(),
            "probe_evidence",
        )?;
        fixtures.push(CsvProbeFixture {
            display_path: display_path(root, &path),
            content,
            expected_tokens,
        });
    }
    Ok(fixtures)
}

fn contains_any_aggregate_label(stdout: &str) -> bool {
    let lower = stdout.to_ascii_lowercase();
    ["sum", "total", "avg", "average", "mean", "max", "min"]
        .iter()
        .any(|label| lower.contains(label))
        || stdout.contains("合計")
        || stdout.contains("平均")
        || stdout.contains("最大")
        || stdout.contains("最小")
}

fn scaffold_paths(root: &Path, goal: Option<&str>) -> Vec<String> {
    match program_location::resolve(root, goal.unwrap_or("")) {
        Ok(location) => vec!["pyproject.toml".to_string(), location.entrypoint],
        Err(_) => Vec::new(),
    }
}

pub(crate) fn contract_scaffold_paths(root: &Path, goal: &str) -> Vec<String> {
    scaffold_paths(root, Some(goal))
}

pub fn complete_scaffold(root: &Path, missing_paths: &[String]) -> anyhow::Result<Vec<String>> {
    let mut created = Vec::new();
    let entrypoint_rel = missing_paths
        .iter()
        .find(|path| python_entrypoint_rel(path))
        .cloned()
        .unwrap_or_else(|| {
            program_location::resolve(root, "")
                .map(|location| location.entrypoint)
                .unwrap_or_else(|_| format!("src/{}/main.py", program_location::DEFAULT_PACKAGE))
        });
    let package = entrypoint_rel
        .strip_prefix("src/")
        .and_then(|tail| tail.strip_suffix("/main.py"))
        .filter(|name| safe_python_package_name(name))
        .unwrap_or(program_location::DEFAULT_PACKAGE);

    for rel in missing_paths {
        if rel == "pyproject.toml" {
            if write_absent(root, &root.join(rel), &canonical_pyproject(package))? {
                created.push(rel.clone());
            }
            continue;
        }
        if python_entrypoint_rel(rel)
            && write_absent(root, &root.join(rel), &canonical_main_py(package))?
        {
            entrypoint_mode::make_entrypoint_executable(root, rel)?;
            created.push(rel.clone());
        }
    }
    Ok(created)
}

fn python_entrypoint_rel(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    normalized.starts_with("src/")
        && normalized.ends_with("/main.py")
        && normalized
            .strip_prefix("src/")
            .and_then(|tail| tail.strip_suffix("/main.py"))
            .is_some_and(safe_python_package_name)
}

fn safe_python_package_name(name: &str) -> bool {
    program_location::safe_python_package_name(name)
}

fn write_absent(root: &Path, path: &Path, content: &str) -> anyhow::Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    crate::tools::host_write::write_file(root, path, content.as_bytes(), "scaffold")
}

fn canonical_pyproject(package: &str) -> String {
    let script = package.replace('_', "-");
    format!(
        "[project]\nname = \"{script}\"\nversion = \"0.1.0\"\nrequires-python = \">=3.9\"\ndependencies = []\n\n[project.scripts]\n{script} = \"{package}.main:main\"\n"
    )
}

fn canonical_main_py(package: &str) -> String {
    format!(
        r#"#!/usr/bin/env python3
import sys


def main() -> int:
    data = " ".join(sys.argv[1:]).strip() or sys.stdin.read().strip()
    if not data:
        data = "ready"
    print(f"{package}: {{data}}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
"#
    )
}

fn verify_invariant_contract(root: &Path, goal: Option<&str>) -> VerificationReport {
    if !root.join("pyproject.toml").is_file() {
        return profile_failure("pyproject.toml missing");
    }
    let location = match program_location::resolve(root, goal.unwrap_or("")) {
        Ok(location) => location,
        Err(issue) if issue.is_multiple_existing_entries() => {
            return VerificationReport::pass();
        }
        Err(issue) => return profile_failure(issue.reason()),
    };
    let entrypoint = root.join(&location.entrypoint);
    if !entrypoint.is_file() {
        return profile_failure(format!(
            "Python CLI entrypoint missing: expected {}",
            location.entrypoint
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(metadata) = std::fs::metadata(&entrypoint) else {
            return profile_failure("Python CLI entrypoint unreadable");
        };
        if metadata.permissions().mode() & 0o111 == 0 {
            return profile_failure(format!(
                "Python CLI entrypoint not executable: {}",
                display_path(root, &entrypoint)
            ));
        }
    }
    VerificationReport::pass()
}

fn compile_report(root: &Path) -> VerificationReport {
    let normalized_command: NormalizedVerifyCommand =
        normalize_verify_command(COMPILE_COMMAND).expect("compile command");
    match verifier_env::run_checked(&normalized_command, root, false) {
        Ok(_) => VerificationReport::pass(),
        Err(err) => {
            let text = err.to_string();
            let full_output =
                FullCommandOutput::from_bounded_executor(root, COMPILE_COMMAND, &text);
            let errors = parse_python_compile_errors(full_output.as_str());
            let mut report = VerificationReport::pass();
            if errors.is_empty() {
                report.push_command_failure(COMPILE_COMMAND, text);
            } else {
                report.push_compile_errors(COMPILE_COMMAND, errors);
            }
            report
        }
    }
}

fn make_entrypoint_executable(root: &Path, goal: Option<&str>) -> anyhow::Result<bool> {
    match program_location::resolve(root, goal.unwrap_or("")) {
        Ok(location) => entrypoint_mode::make_entrypoint_executable(root, &location.entrypoint),
        Err(issue) if issue.is_multiple_existing_entries() => {
            let mut changed = false;
            for package in program_location::existing_src_packages(root) {
                changed |= entrypoint_mode::make_entrypoint_executable(
                    root,
                    &format!("src/{package}/main.py"),
                )?;
            }
            Ok(changed)
        }
        Err(_) => Ok(false),
    }
}

fn entrypoint_path(root: &Path, goal: Option<&str>) -> Option<PathBuf> {
    let location = program_location::resolve(root, goal.unwrap_or("")).ok()?;
    let path = root.join(&location.entrypoint);
    path.is_file().then_some(path)
}

fn parse_python_compile_errors(output: &str) -> Vec<CompileError> {
    let lines = strip_ansi(output)
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut errors = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        let line = lines[index].trim();
        if let Some((path, line_number)) = parse_python_file_line(line) {
            let message = lines
                .iter()
                .skip(index + 1)
                .find_map(|line| {
                    let trimmed = line.trim();
                    trimmed
                        .starts_with("SyntaxError:")
                        .then(|| trimmed.to_string())
                        .or_else(|| {
                            trimmed
                                .starts_with("IndentationError:")
                                .then(|| trimmed.to_string())
                        })
                        .or_else(|| {
                            trimmed
                                .starts_with("TabError:")
                                .then(|| trimmed.to_string())
                        })
                })
                .unwrap_or_else(|| "SyntaxError: invalid syntax".to_string());
            let excerpt = lines
                .iter()
                .skip(index + 1)
                .take(4)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            push_compile_error(
                &mut errors,
                CompileError {
                    path,
                    line: line_number,
                    column: 0,
                    message,
                    excerpt,
                    symbol: None,
                    route_bound: None,
                },
            );
        }
        index += 1;
    }
    errors
}

fn parse_python_file_line(line: &str) -> Option<(String, usize)> {
    let line = line.trim();
    let start = line.find("File \"")? + "File \"".len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    let path = rest[..end].trim_start_matches("./").replace('\\', "/");
    let after = &rest[end + 1..];
    let marker = "line ";
    let line_start = after.find(marker)? + marker.len();
    let line_number = after[line_start..]
        .split(|ch: char| !ch.is_ascii_digit())
        .next()?
        .parse::<usize>()
        .ok()?;
    Some((path, line_number))
}

fn push_compile_error(errors: &mut Vec<CompileError>, error: CompileError) {
    if !errors.iter().any(|existing| {
        existing.path == error.path
            && existing.line == error.line
            && existing.message == error.message
    }) {
        errors.push(error);
    }
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && chars.peek() == Some(&'[') {
            let _ = chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Debug, Clone)]
struct CliRun {
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_cli(
    root: &Path,
    entrypoint: &Path,
    args: &[&str],
    stdin_text: &str,
) -> anyhow::Result<CliRun> {
    let python = python_interpreter(root);
    let mut command = verifier_env::normalized_command_at_root(python, root);
    command
        .arg(entrypoint)
        .args(args)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = bounded_process::spawn_child(&mut command)?;
    if let Some(stdin) = child.stdin.as_mut() {
        stdin.write_all(stdin_text.as_bytes())?;
    }
    drop(child.stdin.take());
    let output = bounded_process::wait_with_timeout(child, PROBE_TIMEOUT)?;
    Ok(cli_run_from_output(output))
}

fn cli_run_from_output(output: bounded_process::BoundedProcessOutput) -> CliRun {
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if output.stdout_dropped_bytes > 0 || output.stderr_dropped_bytes > 0 {
        return CliRun {
            exit_code: None,
            stdout,
            stderr: "python_cli_behavior_probe_output_dropped\n".to_string() + &stderr,
        };
    }
    if output.kind == BoundedProcessOutcomeKind::TimedOut {
        return CliRun {
            exit_code: None,
            stdout,
            stderr: "python_cli_behavior_probe_timeout\n".to_string() + &stderr,
        };
    }
    CliRun {
        exit_code: output.status.and_then(|status| status.code()),
        stdout,
        stderr,
    }
}

fn python_interpreter(root: &Path) -> PathBuf {
    let venv = dependency_setup::python_cli_venv_python(root);
    if venv.is_file() {
        venv
    } else {
        PathBuf::from("python3")
    }
}

fn write_behavior_report(
    root: &Path,
    status: &'static str,
    reasons: Vec<String>,
    details: Option<serde_json::Value>,
) -> anyhow::Result<ProfileBehaviorProbeReport> {
    let dir = crate::runtime_paths::evidence_dir(root);
    let path = dir.join("python-cli-behavior.json");
    let value = json!({
        "profile": "python-cli",
        "status": status,
        "ok": status == "pass",
        "reasons": reasons,
        "details": details.unwrap_or_else(|| json!({})),
    });
    let content = format!("{}\n", serde_json::to_string_pretty(&value)?);
    let _ =
        crate::tools::host_write::write_file(root, &path, content.as_bytes(), "probe_evidence")?;
    Ok(ProfileBehaviorProbeReport {
        status,
        reasons: value
            .get("reasons")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_string)
            .collect(),
        evidence_path: Some(display_path(root, &path)),
    })
}

fn display_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        Action, Config, NarrationMode, OpenAiApi, PlanPreset, PromptLayout, Provider,
    };
    use crate::planner::runner::run_step_plan;
    use crate::planner::step_plan::{PlanStep, StepPlan};
    use crate::providers::{AssistantReply, ChatClient};
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolSpec;

    #[derive(Clone)]
    struct TestClient;

    impl ChatClient for TestClient {
        fn label(&self) -> &str {
            "unused"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            Ok(AssistantReply::text("verification ready"))
        }
    }

    #[test]
    fn python_compile_parser_extracts_syntax_error() {
        let output = r#"
*** Error compiling 'src/demo/main.py'...
  File "src/demo/main.py", line 2
    if True print("x")
            ^^^^^
SyntaxError: invalid syntax
"#;
        let errors = parse_python_compile_errors(output);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "src/demo/main.py");
        assert_eq!(errors[0].line, 2);
        assert_eq!(errors[0].message, "SyntaxError: invalid syntax");
    }

    #[test]
    fn package_name_normalizes_project_name() {
        assert_eq!(
            program_location::python_package_from_project_name("hello-cli"),
            "hello_cli"
        );
        assert_eq!(
            program_location::python_package_from_project_name("7-tool"),
            "_7_tool"
        );
    }

    #[test]
    fn explicit_python_filenames_bind_goal_named_packages() {
        let dir = tempfile::tempdir().unwrap();

        for (goal, expected) in [
            (
                "Create a small CLI greet.py that prints a greeting",
                "src/greet/main.py",
            ),
            ("Create a CLI wc.py that counts stdin", "src/wc/main.py"),
            ("greet.pyを作ってください。", "src/greet/main.py"),
            ("Create wc.py.", "src/wc/main.py"),
            (
                "Implement the entrypoint at src/csv_stats/main.py",
                "src/csv_stats/main.py",
            ),
        ] {
            assert_eq!(
                PythonCliProfile.expected_scaffold_paths(dir.path(), goal),
                vec!["pyproject.toml".to_string(), expected.to_string()]
            );
        }
    }

    #[test]
    fn package_identity_prefers_explicit_goal_then_existing_project_then_app() {
        let dir = tempfile::tempdir().unwrap();

        assert_eq!(
            PythonCliProfile.setup_scaffold_paths(dir.path()),
            vec!["pyproject.toml", "src/app/main.py"]
        );
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"existing-tool\"\n",
        )
        .unwrap();
        assert_eq!(
            PythonCliProfile.expected_scaffold_paths(dir.path(), "Build a Python CLI"),
            vec!["pyproject.toml", "src/existing_tool/main.py"]
        );
        assert_eq!(
            PythonCliProfile.expected_scaffold_paths(dir.path(), "Build greet.py"),
            vec!["pyproject.toml", "src/greet/main.py"]
        );
    }

    #[test]
    fn goal_named_scaffold_never_creates_the_legacy_default_package() {
        for goal in ["Create greet.py", "Create wc.py"] {
            let dir = tempfile::tempdir().unwrap();
            let paths = PythonCliProfile.expected_scaffold_paths(dir.path(), goal);

            complete_scaffold(dir.path(), &paths).unwrap();

            assert!(dir.path().join(&paths[1]).is_file(), "{goal}: {paths:?}");
            assert!(!dir.path().join("src/anvil_app").exists(), "{goal}");
        }
    }

    #[test]
    fn goal_named_invariant_does_not_accept_an_unrelated_existing_package() {
        let dir = tempfile::tempdir().unwrap();
        complete_scaffold(
            dir.path(),
            &[
                "pyproject.toml".to_string(),
                "src/legacy_app/main.py".to_string(),
            ],
        )
        .unwrap();

        let report = verify_invariant_contract(dir.path(), Some("Create greet.py"));

        assert!(!report.is_pass(), "{report:?}");
        assert!(!dir.path().join("src/greet/main.py").exists());
    }

    #[test]
    fn python_interpreter_keeps_existing_venv_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let venv = dependency_setup::python_cli_venv_python(dir.path());
        std::fs::create_dir_all(venv.parent().unwrap()).unwrap();
        std::fs::write(&venv, b"venv-python").unwrap();

        assert_eq!(python_interpreter(dir.path()), venv);
    }

    #[test]
    fn python_cli_expectations_use_python3() {
        let dir = tempfile::tempdir().unwrap();
        let expectations = PythonCliProfile.quality_expectations(dir.path(), "build a CLI");

        assert_eq!(expectations.preferred_verify, vec![COMPILE_COMMAND]);
        assert_eq!(python_interpreter(dir.path()), PathBuf::from("python3"));
    }

    #[test]
    fn goal_derived_src_entrypoint_layout_passes_the_behavior_probe() {
        let dir = tempfile::tempdir().unwrap();
        let goal = "Create a wordcount.py CLI that counts words from stdin";

        let paths = PythonCliProfile.expected_scaffold_paths(dir.path(), goal);
        assert_eq!(
            paths,
            vec![
                "pyproject.toml".to_string(),
                "src/wordcount/main.py".to_string()
            ],
            "planner placement must match the probe's src/<package>/main.py requirement"
        );
        complete_scaffold(dir.path(), &paths).unwrap();

        let report = PythonCliProfile
            .behavior_probe(dir.path(), goal, &[], false)
            .unwrap();

        assert_eq!(report.status, "pass", "{report:?}");
        assert!(report.reasons.is_empty(), "{report:?}");
    }

    #[test]
    #[cfg(unix)]
    fn python_cli_plan_run_passes_with_python3_only_path() {
        use std::os::unix::fs::symlink;

        let python3 = active_python3_executable().expect("python3 must be available for tests");
        let bin_dir = tempfile::tempdir().unwrap();
        symlink(&python3, bin_dir.path().join("python3")).unwrap();
        symlink("/bin/sh", bin_dir.path().join("sh")).unwrap();
        symlink("/bin/bash", bin_dir.path().join("bash")).unwrap();
        assert!(!bin_dir.path().join("python").exists());

        let workspace = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "planner::profiles::python_cli::tests::python_cli_plan_run_python3_only_path_child",
            ])
            .env("PATH", bin_dir.path())
            .env("COMMANDAGENT_TEST_PYTHON3_ONLY_ROOT", workspace.path())
            .output()
            .unwrap();

        assert!(
            output.status.success(),
            "child plan-run failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "spawned by python_cli_plan_run_passes_with_python3_only_path"]
    #[cfg(unix)]
    fn python_cli_plan_run_python3_only_path_child() {
        let (_sandbox, fallback_root) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let root = std::env::var_os("COMMANDAGENT_TEST_PYTHON3_ONLY_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| fallback_root.path().to_path_buf());
        let paths = vec!["pyproject.toml".to_string(), "src/app/main.py".to_string()];
        complete_scaffold(&root, &paths).unwrap();
        std::fs::write(
            root.join("src/app/main.py"),
            "import argparse\nimport sys\n\np = argparse.ArgumentParser(prog='app')\np.add_argument('text', nargs='*')\na = p.parse_args()\nvalue = ' '.join(a.text).strip() or sys.stdin.read().strip() or 'ready'\nprint('app: ' + value)\n",
        )
        .unwrap();
        std::fs::write(
            root.join("README.md"),
            "# app\n\n## Usage\n\n```console\n$ python3 src/app/main.py hello\napp: hello\n```\n",
        )
        .unwrap();
        let invariant = verify_invariant_contract(&root, None);
        assert!(invariant.is_pass(), "{invariant:?}");
        let compile = compile_report(&root);
        assert!(compile.is_pass(), "{compile:?}");
        let plan = StepPlan {
            goal: "Build a small Python CLI".to_string(),
            steps: vec![PlanStep {
                id: "verify-python-cli".to_string(),
                kind: "verify".to_string(),
                expected_result: "pass".to_string(),
                instruction: "Verify the Python CLI syntax".to_string(),
                expected_paths: paths,
                verify: vec![COMPILE_COMMAND.to_string()],
            }],
        };
        let mut client = TestClient;
        std::fs::write(root.join("events.jsonl"), "{\"event\":\"run_start\"}\n").unwrap();

        let result = run_step_plan(&mut client, &plan, &test_config(root)).unwrap();

        assert_eq!(result, "plan-run complete: 1 steps");
    }

    #[test]
    fn behavior_probe_stderr_snippet_keeps_last_traceback_line() {
        let dir = tempfile::tempdir().unwrap();
        let paths = vec!["pyproject.toml".to_string(), "src/app/main.py".to_string()];
        complete_scaffold(dir.path(), &paths).unwrap();
        std::fs::write(
            dir.path().join("src/app/main.py"),
            "def fail(n):\n    if n == 0:\n        raise TypeError('unsupported operand type(s) for |: ' + 'x' * 400)\n    fail(n - 1)\n\nfail(20)\n",
        )
        .unwrap();

        let report = PythonCliProfile
            .behavior_probe(dir.path(), "Build a small CLI", &[], false)
            .unwrap();

        assert_eq!(report.status, "failed", "{report:?}");
        let evidence = std::fs::read_to_string(
            dir.path()
                .join(".commandagent/evidence/python-cli-behavior.json"),
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&evidence).unwrap();
        let stderr = value["details"]["first_stderr"]
            .as_str()
            .unwrap_or_default();
        assert!(
            stderr.contains("TypeError: unsupported operand type(s)"),
            "{stderr}"
        );
        assert!(
            stderr.chars().count() <= eval_events::SNIPPET_LIMIT,
            "{stderr}"
        );
    }

    #[test]
    fn complete_scaffold_creates_python_cli_pyproject_and_entrypoint() {
        let dir = tempfile::tempdir().unwrap();

        let created = complete_scaffold(
            dir.path(),
            &[
                "pyproject.toml".to_string(),
                "src/csv_stats/main.py".to_string(),
            ],
        )
        .unwrap();

        assert_eq!(
            created,
            vec![
                "pyproject.toml".to_string(),
                "src/csv_stats/main.py".to_string()
            ]
        );
        let pyproject = std::fs::read_to_string(dir.path().join("pyproject.toml")).unwrap();
        assert!(pyproject.contains("name = \"csv-stats\""), "{pyproject}");
        assert!(
            pyproject.contains("csv-stats = \"csv_stats.main:main\""),
            "{pyproject}"
        );
        let main = std::fs::read_to_string(dir.path().join("src/csv_stats/main.py")).unwrap();
        assert!(main.contains("def main()"), "{main}");
        assert!(main.contains("csv_stats: {data}"), "{main}");
        assert!(!main.contains("anvil_app"), "{main}");
        assert!(verify_invariant_contract(dir.path(), None).is_pass());
    }

    #[test]
    fn before_phase_does_not_pre_provision_an_identityless_workspace() {
        let dir = tempfile::tempdir().unwrap();

        crate::planner::profile::profile_before_phase(dir.path(), "python-cli").unwrap();

        assert!(!dir.path().join("pyproject.toml").exists());
        assert!(!dir.path().join("src").exists());
        assert!(!dir.path().join("src/anvil_app").exists());
    }

    #[test]
    fn before_phase_does_not_materialize_a_pyproject_only_identity() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"greet-cli\"\n",
        )
        .unwrap();

        crate::planner::profile::profile_before_phase(dir.path(), "python-cli").unwrap();

        assert!(!dir.path().join("src").exists());
        assert!(!dir.path().join("src/anvil_app").exists());
    }

    #[test]
    fn before_phase_completes_metadata_for_an_existing_source_package() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/greet")).unwrap();
        std::fs::write(dir.path().join("src/greet/main.py"), "print('hello')\n").unwrap();

        crate::planner::profile::profile_before_phase(dir.path(), "python-cli").unwrap();

        let pyproject = std::fs::read_to_string(dir.path().join("pyproject.toml")).unwrap();
        assert!(pyproject.contains("name = \"greet\""), "{pyproject}");
        assert!(!dir.path().join("src/app").exists());
        assert!(!dir.path().join("src/anvil_app").exists());
    }

    #[test]
    fn before_phase_never_materializes_a_second_metadata_named_package() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"anvil-app\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("src/wc")).unwrap();
        std::fs::write(dir.path().join("src/wc/main.py"), "print('wc')\n").unwrap();

        crate::planner::profile::profile_before_phase(dir.path(), "python-cli").unwrap();

        assert!(dir.path().join("src/wc/main.py").is_file());
        assert!(!dir.path().join("src/anvil_app").exists());
        assert!(!dir.path().join("src/app").exists());
    }

    #[test]
    fn before_phase_two_source_entries_continues_without_creating_pyproject() {
        let dir = tempfile::tempdir().unwrap();
        for package in ["alpha", "beta"] {
            std::fs::create_dir_all(dir.path().join("src").join(package)).unwrap();
            std::fs::write(
                dir.path().join("src").join(package).join("main.py"),
                "print('ok')\n",
            )
            .unwrap();
        }

        let snapshot = crate::planner::profile::profile_before_phase(dir.path(), "python-cli")
            .expect("two entries must not stop before the phase");

        assert!(matches!(snapshot, ProfileSnapshot::None));
        assert!(!dir.path().join("pyproject.toml").exists());
        assert!(dir.path().join("src/alpha/main.py").is_file());
        assert!(dir.path().join("src/beta/main.py").is_file());

        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"app\"\n",
        )
        .unwrap();
        let report = PythonCliProfile.verify_final(dir.path(), "Build a CLI");
        let reason = report.primary_reason();
        assert!(reason.contains("src/alpha/main.py"), "{reason}");
        assert!(reason.contains("src/beta/main.py"), "{reason}");
        assert!(
            reason.contains("must have exactly one src/<package>/main.py"),
            "{reason}"
        );
    }

    #[test]
    fn complete_scaffold_never_overwrites_python_cli_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/custom_app")).unwrap();
        let pyproject = "[project]\nname = \"custom-app\"\nversion = \"9.9.9\"\n";
        let main = "print('custom')\n";
        std::fs::write(dir.path().join("pyproject.toml"), pyproject).unwrap();
        std::fs::write(dir.path().join("src/custom_app/main.py"), main).unwrap();

        let created = complete_scaffold(
            dir.path(),
            &[
                "pyproject.toml".to_string(),
                "src/custom_app/main.py".to_string(),
            ],
        )
        .unwrap();

        assert!(created.is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("pyproject.toml")).unwrap(),
            pyproject
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("src/custom_app/main.py")).unwrap(),
            main
        );
    }

    #[cfg(unix)]
    fn active_python3_executable() -> Option<PathBuf> {
        let output = std::process::Command::new("python3")
            .args(["-c", "import sys; print(sys.executable)"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let path = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
        path.is_file().then_some(path)
    }

    fn test_config(root: PathBuf) -> Config {
        let eval_events_path = Some(root.join("events.jsonl"));
        Config {
            workspace_root: root,
            state_dir: PathBuf::from("state"),
            eval_events_path,
            completion_contract_path: None,
            yes: true,
            offline: false,
            context_budget: 1000,
            model: "test".to_string(),
            provider: Provider::Ollama,
            tool_protocol: None,
            openai_api: OpenAiApi::ChatCompletions,
            prompt_layout: PromptLayout::Stable,
            plan_preset: PlanPreset::None,
            intent_override: None,
            planner_model: "test".to_string(),
            planner_provider: Provider::Ollama,
            planner_think: Some(crate::config::OllamaThink::False),
            classifier_model: "test".to_string(),
            classifier_provider: Provider::Ollama,
            openai_compatible: None,
            ollama_host: "http://localhost:11434".to_string(),
            ollama_think: None,
            lm_studio_host: "http://localhost:1234".to_string(),
            num_predict: 100,
            max_iterations: 1,
            recovery_plan_auto_runs: 0,
            chat_timeout_secs: 1,
            chat_timeout_source: "override:test".to_string(),
            field_sources: crate::config::ConfigFieldSources::default(),
            chat_retries: 0,
            stream: false,
            resume: None,
            fresh_session: false,
            no_footer: true,
            narration: NarrationMode::Normal,
            profile: "python-cli".to_string(),
            profile_explicit: true,
            profile_inference: None,
            style: "default".to_string(),
            action: Action::Repl,
        }
    }

    fn probe_output(
        stdout: &[u8],
        stderr: &[u8],
        stdout_dropped_bytes: u64,
        stderr_dropped_bytes: u64,
    ) -> bounded_process::BoundedProcessOutput {
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg("exit 0")
            .status()
            .unwrap();
        bounded_process::BoundedProcessOutput {
            kind: BoundedProcessOutcomeKind::Exited,
            status: Some(status),
            stdout: stdout.to_vec(),
            stderr: stderr.to_vec(),
            elapsed: Duration::ZERO,
            stdout_dropped_bytes,
            stderr_dropped_bytes,
            stdout_seam: None,
            stderr_seam: None,
        }
    }

    #[test]
    fn cli_run_marks_dropped_output_as_failed_probe() {
        let complete = cli_run_from_output(probe_output(b"ok\n", b"diag\n", 0, 0));
        assert_eq!(complete.exit_code, Some(0));
        assert_eq!(complete.stderr, "diag\n");

        for (stdout_dropped, stderr_dropped) in [(1, 0), (0, 1)] {
            let dropped = cli_run_from_output(probe_output(
                b"partial\n",
                b"diag\n",
                stdout_dropped,
                stderr_dropped,
            ));
            assert_eq!(dropped.exit_code, None);
            assert!(
                dropped
                    .stderr
                    .starts_with("python_cli_behavior_probe_output_dropped"),
                "{}",
                dropped.stderr
            );
            assert!(dropped.stderr.contains("diag"));
        }
    }

    #[test]
    #[cfg(unix)]
    fn read_only_refuses_entrypoint_chmod_and_allowed_sets_exec_bit() {
        use crate::tools::allow_policy::{AllowTarget, install};
        use crate::tools::host_write::{TestEventsGuard, reset_for_tests};
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let relative = "src/app/main.py";
        let entrypoint = dir.path().join(relative);
        std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
        crate::exec_fixture::stage(&entrypoint, Some("print('ok')\n"), "644");
        let events = dir.path().join(".commandagent/events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _read_only = install(false, &[AllowTarget::Read]);

        assert!(!entrypoint_mode::make_entrypoint_executable(dir.path(), relative).unwrap());
        let mode = std::fs::metadata(&entrypoint).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0, "read-only must leave the entrypoint mode");
        let text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(
            text.contains(r#""event":"host_write_suppressed""#),
            "{text}"
        );
        assert!(text.contains(r#""operation":"chmod""#), "{text}");
        assert!(text.contains(r#""path":"src/app/main.py""#), "{text}");
        assert!(text.contains(r#""trigger":"entrypoint_chmod""#), "{text}");
        drop(_read_only);

        let _write = install(false, &[AllowTarget::Read, AllowTarget::Write]);
        assert!(entrypoint_mode::make_entrypoint_executable(dir.path(), relative).unwrap());
        let mode = std::fs::metadata(&entrypoint).unwrap().permissions().mode();
        assert_ne!(mode & 0o111, 0, "allowed write must set the exec bit");
    }

    #[test]
    fn read_only_refuses_named_package_scaffold_and_allowed_scaffold_creates_it() {
        use crate::tools::allow_policy::{AllowTarget, install};
        use crate::tools::host_write::{TestEventsGuard, reset_for_tests};

        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".commandagent/events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let missing = [
            "pyproject.toml".to_string(),
            "src/notes_cli/main.py".to_string(),
        ];
        let _read_only = install(false, &[AllowTarget::Read]);
        let created = complete_scaffold(dir.path(), &missing).unwrap();
        assert!(created.is_empty());
        assert!(!dir.path().join("pyproject.toml").exists());
        assert!(!dir.path().join("src/notes_cli/main.py").exists());
        let text = std::fs::read_to_string(&events).unwrap_or_default();
        for path in ["pyproject.toml", "src/notes_cli/main.py"] {
            assert!(
                text.contains(&format!(r#""path":"{path}""#)),
                "{path}: {text}"
            );
        }
        assert!(text.contains(r#""trigger":"scaffold""#), "{text}");
        drop(_read_only);

        let _ = std::fs::remove_file(&events);
        reset_for_tests();
        let _write = install(false, &[AllowTarget::Read, AllowTarget::Write]);
        let created = complete_scaffold(dir.path(), &missing).unwrap();
        assert_eq!(created, missing);
        let pyproject = std::fs::read_to_string(dir.path().join("pyproject.toml")).unwrap();
        assert!(pyproject.contains("name = \"notes-cli\""), "{pyproject}");
        assert!(
            pyproject.contains("notes-cli = \"notes_cli.main:main\""),
            "{pyproject}"
        );
        assert!(dir.path().join("src/notes_cli/main.py").is_file());
        let text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(!text.contains("host_write_suppressed"), "{text}");
    }
}
