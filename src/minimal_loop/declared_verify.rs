//! Lightweight user-declared verification (Issue #1515).
//!
//! The declaration lives on `ConfigFieldSources` and is fixed at startup. This
//! leaf builds session-local contract views, executes declared commands with
//! the existing bounded verifier environment, records their per-command
//! results, and decides the declared verification outcome.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};

use crate::config::{Action, Config};
use crate::eval_events::{self, CompletionProjection};
use crate::minimal_loop::build_verifier::{
    self, BuildVerifierLifecycleObservation, BuildVerifierStatus,
};
use crate::minimal_loop::completion::CompletionContract;
use crate::minimal_loop::dependency_setup::NodeDependencySetupAuthority;
use crate::minimal_loop::loop_run::workspace_progress;
use crate::minimal_loop::loop_run::{RunSessionOptions, RunSessionScope};
use crate::minimal_loop::verifier_env;
use crate::planner::verify::{
    NormalizedVerifyCommand, VerificationReport, normalize_verify_command,
};
use crate::tools::bash::BashOutcomeKind;
use crate::verification::build_report::{self, BuildReportMode, BuildStatusInput};

pub(crate) const EVENT_CONFIGURED: &str = "declared_verify_configured";
pub(crate) const EVENT_RESULT: &str = "declared_verify_result";
pub(crate) const EVENT_BASELINE: &str = "declared_verify_baseline";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct CommandResult {
    pub command: String,
    pub exit_code: Option<i32>,
    pub status: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct CommandRun {
    pub status: &'static str,
    pub exit_code: Option<i32>,
    pub outcome: Result<String, String>,
}

impl CommandRun {
    fn result(&self, command: &str) -> CommandResult {
        CommandResult {
            command: command.to_string(),
            exit_code: self.exit_code,
            status: self.status.to_string(),
            source: "declared".to_string(),
            note: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct VetoDecision {
    status: &'static str,
    verified_mark: Option<String>,
}

fn declaration_visible(options: &RunSessionOptions) -> bool {
    options.scope == RunSessionScope::MinimalLoop
        && options.final_repair.is_none()
        && options.contract_runtime_enabled()
}

/// The declaration commands a session's contract view actually carries.
pub(crate) fn visible_commands<'a>(
    config: &'a Config,
    options: &RunSessionOptions,
) -> Option<&'a [String]> {
    (declaration_visible(options) && config.field_sources.declared_verify.is_active())
        .then_some(config.field_sources.declared_verify.commands.as_slice())
}

/// Loads the contract-only view and the session-local contract+declaration view.
///
/// With no declaration both views are the same contract, preserving every
/// existing behavior. The combined view is never written to disk.
pub(crate) fn load_contract_views(
    config: &Config,
    options: &RunSessionOptions,
) -> anyhow::Result<(Option<CompletionContract>, Option<CompletionContract>)> {
    let contract = if options.contract_runtime_enabled() || options.contract_path_merge_enabled() {
        CompletionContract::load_for_config(config)?
    } else {
        None
    };
    let declared = &config.field_sources.declared_verify;
    if !declared.is_active() || !declaration_visible(options) {
        return Ok((contract.clone(), contract));
    }
    ensure_configured_event(config);
    let combined = match &contract {
        Some(existing) => {
            let mut combined = existing.clone();
            for command in &declared.commands {
                if !combined
                    .verify_commands
                    .iter()
                    .any(|existing| existing.trim() == command.trim())
                {
                    combined.verify_commands.push(command.clone());
                }
            }
            Some(combined)
        }
        None => Some(CompletionContract {
            required_paths: Vec::new(),
            protected_paths: Vec::new(),
            verify_commands: declared.commands.clone(),
            fix_reproducer_command: None,
            profile: None,
            goal: None,
            required_capabilities: Vec::new(),
            deterministic_oracles: Vec::new(),
            required_evidence: Vec::new(),
            evidence_hint_tokens: Vec::new(),
            required_obligations: Vec::new(),
            deferred_verify_requirements: Vec::new(),
            verify_repair_cap: 2,
        }),
    };
    Ok((contract, combined))
}

fn contract_covers_declaration(contract: &CompletionContract, declared: &[String]) -> bool {
    declared.iter().all(|command| {
        contract
            .verify_commands
            .iter()
            .any(|existing| existing.trim() == command.trim())
    })
}

/// Verifies a contract, collecting declared command results when the view
/// contains the declaration.
pub(crate) fn verify_contract(
    contract: &CompletionContract,
    root: &Path,
    goal: &str,
    setup_authority: NodeDependencySetupAuthority,
    offline: bool,
    declared: Option<&[String]>,
    run_profile: &str,
) -> (
    VerificationReport,
    Vec<crate::minimal_loop::build_verifier::BuildVerifierLifecycleObservation>,
    Vec<CommandResult>,
) {
    let declared = declared.filter(|commands| contract_covers_declaration(contract, commands));
    contract.verify_with_goal_observed_inner(
        root,
        goal,
        setup_authority,
        Path::new("npm"),
        offline,
        declared,
        run_profile,
    )
}

/// Verifies one contract command, recording a declared result when the
/// session-local combined view includes the declaration.
#[allow(
    clippy::too_many_arguments,
    reason = "moved contract command verification state"
)]
pub(crate) fn verify_contract_command(
    contract: &CompletionContract,
    command: &str,
    declared: Option<&[String]>,
    root: &Path,
    setup_authority: NodeDependencySetupAuthority,
    npm_program: &Path,
    offline: bool,
    report: &mut VerificationReport,
    build_verifier_observations: &mut Vec<BuildVerifierLifecycleObservation>,
    declared_results: &mut Vec<CommandResult>,
) {
    let declared_command = declared
        .is_some_and(|commands| commands.iter().any(|entry| entry.trim() == command.trim()));
    if let Some(build_requirement) = build_verifier::requirement_from_deferred(
        command,
        contract.active_profile(),
        "completion verify command",
        "completion_contract",
        "required",
    ) {
        let lifecycle =
            build_verifier::observe_requirement_lifecycle_with_setup_program_and_offline(
                root,
                &build_requirement,
                setup_authority,
                npm_program,
                offline,
            );
        let observation = lifecycle.final_observation().clone();
        build_report::push_build_status(
            report,
            BuildStatusInput {
                mode: BuildReportMode::Required,
                status: observation.status,
                command,
                reason: &lifecycle.final_reason,
                compile_errors: &observation.compile_errors,
            },
        );
        build_verifier_observations.push(lifecycle);
        if declared_command {
            declared_results.push(result(
                command,
                match observation.status {
                    BuildVerifierStatus::Passed => "passed",
                    BuildVerifierStatus::Failed => "failed",
                    _ => "not_run",
                },
                None,
            ));
        }
        return;
    }
    let normalized_command = match normalize_verify_command(command) {
        Ok(command) => command,
        Err(err) => {
            if declared_command {
                declared_results.push(result(command, "failed", None));
            }
            report.push_command_failure(command.to_string(), err.to_string());
            return;
        }
    };
    if let Some(verdict) = crate::planner::verify::host_check_segment::judge_token(
        &normalized_command,
        root,
        contract.active_profile(),
    ) {
        let failed = verdict.is_err();
        if declared_command {
            declared_results.push(result(
                command,
                if failed { "failed" } else { "passed" },
                None,
            ));
        }
        if let Err(reason) = verdict {
            report.push_command_failure(command.to_string(), reason);
        }
        return;
    }
    let outcome: Result<String, String> = if declared_command {
        execute_and_record(
            &normalized_command,
            normalized_command.as_str(),
            root,
            offline,
            declared_results,
        )
    } else {
        crate::minimal_loop::verifier_env::run_checked(&normalized_command, root, offline)
            .map_err(|err| err.to_string())
    };
    match outcome {
        Ok(output) => {
            let failure = if declared_command {
                None
            } else if command.contains("npm") && contains_zero_tests(&output) {
                Some("Node 0 tests rejected".to_string())
            } else {
                crate::minimal_loop::completion::classify_python_test_discovery_failure(
                    root, command, &output,
                )
            };
            if let Some(reason) = failure {
                report.push_command_failure(command.to_string(), reason);
            }
        }
        Err(err) => {
            if crate::minimal_loop::completion::is_dependency_missing(command, &err) {
                if declared_command && let Some(last) = declared_results.last_mut() {
                    last.status = "not_run".to_string();
                }
                report.push_dependency_missing(command.to_string());
            } else {
                let reason =
                    crate::minimal_loop::completion::classify_python_test_discovery_failure(
                        root, command, &err,
                    )
                    .unwrap_or(err);
                report.push_command_failure(command.to_string(), reason);
            }
        }
    }
}

pub(crate) fn result(command: &str, status: &str, exit_code: Option<i32>) -> CommandResult {
    CommandResult {
        command: command.to_string(),
        exit_code,
        status: status.to_string(),
        source: "declared".to_string(),
        note: None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TestCountCheck {
    NotRunner,
    Passed,
    ZeroTests(String),
    CannotCheck(String),
}

/// Executes one declared command and records its result. A zero-test success
/// is reported as a failed declared verification; an unreadable test count is
/// recorded as "not_recorded" with its note and never counts as passed.
pub(crate) fn execute_and_record(
    command: &NormalizedVerifyCommand,
    recorded_command: &str,
    root: &Path,
    offline: bool,
    results: &mut Vec<CommandResult>,
) -> Result<String, String> {
    let run = execute_declared_command(command, root, offline);
    let mut result = run.result(recorded_command);
    if let Ok(output) = &run.outcome {
        match check_test_count(recorded_command, output) {
            TestCountCheck::ZeroTests(reason) => {
                result.status = "failed".to_string();
                result.note = Some(reason.clone());
                results.push(result);
                return Err(reason);
            }
            TestCountCheck::CannotCheck(reason) => {
                result.status = "not_recorded".to_string();
                result.note = Some(reason);
                results.push(result);
                return Ok(output.clone());
            }
            TestCountCheck::NotRunner | TestCountCheck::Passed => {}
        }
    }
    results.push(result);
    run.outcome
}

/// Rejects a successful run of a known test runner (including npm) that ran
/// zero tests, using the number-boundary check for npm output.
#[cfg(test)]
pub(crate) fn zero_test_failure(command: &str, output: &str) -> Option<String> {
    zero_test_reason(command, output)
}

/// Reads each known runner's own test-count output. A count that cannot be
/// read is explicitly "cannot be checked" and is neither zero nor passed.
pub(crate) fn check_test_count(command: &str, output: &str) -> TestCountCheck {
    let command_lower = command.to_ascii_lowercase();
    let lower = output.to_ascii_lowercase();
    if is_known_test_runner(&command_lower)
        && output.contains("[commandagent: verifier output truncated at ")
    {
        return TestCountCheck::CannotCheck(format!(
            "cannot be checked: command output was truncated for `{command}`"
        ));
    }
    if command_lower.contains("cargo test") {
        let summary_lines = lower
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with("test result:"))
            .collect::<Vec<_>>();
        if !summary_lines.is_empty() {
            let mut executed = 0usize;
            let mut saw_counts = false;
            for line in summary_lines {
                let tokens = token_list(line);
                let passed = max_count_before_word(&tokens, "passed");
                let failed = max_count_before_word(&tokens, "failed");
                if passed.is_none() && failed.is_none() {
                    continue;
                }
                saw_counts = true;
                executed += passed.unwrap_or(0) + failed.unwrap_or(0);
            }
            if !saw_counts {
                return TestCountCheck::CannotCheck(format!(
                    "cannot be checked: cargo test output did not report test counts for `{command}`"
                ));
            }
            if executed == 0 {
                return TestCountCheck::ZeroTests(format!(
                    "declared verify command ran zero tests: {command}"
                ));
            }
            return TestCountCheck::Passed;
        }
        let counts = lower
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                let rest = line.strip_prefix("running ")?;
                let number = rest
                    .strip_suffix(" tests")
                    .or_else(|| rest.strip_suffix(" test"))?
                    .trim();
                number.parse::<usize>().ok()
            })
            .collect::<Vec<_>>();
        if counts.is_empty() {
            return TestCountCheck::CannotCheck(format!(
                "cannot be checked: cargo test output did not report a test count for `{command}`"
            ));
        }
        if counts.iter().all(|count| *count == 0) {
            return TestCountCheck::ZeroTests(format!(
                "declared verify command ran zero tests: {command}"
            ));
        }
        return TestCountCheck::Passed;
    }
    if command_lower.contains("go test") {
        let mut saw_zero_marker = false;
        for line in lower.lines() {
            let line = line.trim();
            if line.split_whitespace().next() == Some("ok")
                && !line.contains("[no tests to run]")
                && !line.contains("[no test files]")
            {
                return TestCountCheck::Passed;
            }
            if line.contains("[no test files]")
                || line.contains("[no tests to run]")
                || line.contains("no test files")
                || line.contains("no tests to run")
            {
                saw_zero_marker = true;
            }
        }
        if lower.contains("=== run") || lower.contains("--- pass") {
            return TestCountCheck::Passed;
        }
        if saw_zero_marker {
            return TestCountCheck::ZeroTests(format!(
                "declared verify command ran zero tests: {command}"
            ));
        }
        return TestCountCheck::CannotCheck(format!(
            "cannot be checked: go test output did not report package results for `{command}`"
        ));
    }
    if command_lower.contains("pytest") || command_lower.contains("py.test") {
        if lower.contains("no tests ran")
            || lower.contains("ran 0 tests")
            || lower.contains("collected 0 items")
        {
            return TestCountCheck::ZeroTests(format!(
                "declared verify command ran zero tests: {command}"
            ));
        }
        let tokens = token_list(&lower);
        let executed = max_count_before_word(&tokens, "passed").unwrap_or(0)
            + max_count_before_word(&tokens, "failed").unwrap_or(0);
        if executed > 0 {
            return TestCountCheck::Passed;
        }
        if max_count_before_word(&tokens, "skipped").is_some_and(|count| count > 0) {
            return TestCountCheck::ZeroTests(format!(
                "declared verify command ran zero tests: {command}"
            ));
        }
        return TestCountCheck::CannotCheck(format!(
            "cannot be checked: pytest output did not report executed test counts for `{command}`"
        ));
    }
    if command_lower.contains("node --test") {
        if let Some(passed) = node_reported_count(&lower, "pass") {
            let failed = node_reported_count(&lower, "fail").unwrap_or(0);
            if passed + failed > 0 {
                return TestCountCheck::Passed;
            }
            return TestCountCheck::ZeroTests(format!(
                "declared verify command ran zero tests: {command}"
            ));
        }
        if let Some(tests) = node_reported_count(&lower, "tests") {
            if tests == 0 {
                return TestCountCheck::ZeroTests(format!(
                    "declared verify command ran zero tests: {command}"
                ));
            }
            return TestCountCheck::Passed;
        }
        return TestCountCheck::CannotCheck(format!(
            "cannot be checked: node --test output did not report a test count for `{command}`"
        ));
    }
    if command_lower.contains("python") && command_lower.contains("unittest") {
        let tokens = token_list(&lower);
        let ran =
            max_count_before_word(&tokens, "tests").max(max_count_before_word(&tokens, "test"));
        let Some(ran) = ran else {
            return TestCountCheck::CannotCheck(format!(
                "cannot be checked: python unittest output did not report a test count for `{command}`"
            ));
        };
        if ran == 0 {
            return TestCountCheck::ZeroTests(format!(
                "declared verify command ran zero tests: {command}"
            ));
        }
        let skipped = max_count_after_word(&tokens, "skipped").unwrap_or(0);
        if skipped >= ran {
            return TestCountCheck::ZeroTests(format!(
                "declared verify command ran zero tests: {command}"
            ));
        }
        return TestCountCheck::Passed;
    }
    if command_lower.contains("npm") && contains_zero_tests(output) {
        return TestCountCheck::ZeroTests("Node 0 tests rejected".to_string());
    }
    TestCountCheck::NotRunner
}

fn is_known_test_runner(command_lower: &str) -> bool {
    [
        "cargo test",
        "go test",
        "pytest",
        "py.test",
        "node --test",
        "npm",
    ]
    .into_iter()
    .any(|runner| command_lower.contains(runner))
        || (command_lower.contains("python") && command_lower.contains("unittest"))
}

fn token_list(text: &str) -> Vec<&str> {
    text.split(|character: char| {
        character.is_whitespace() || matches!(character, ',' | ';' | '(' | ')' | '=' | ':')
    })
    .filter(|token| !token.is_empty())
    .collect()
}

fn max_count_before_word(tokens: &[&str], word: &str) -> Option<usize> {
    let mut max = None;
    for pair in tokens.windows(2) {
        let token = pair[1].trim_matches(|character: char| !character.is_ascii_alphabetic());
        if token == word
            && let Ok(count) = pair[0].parse::<usize>()
        {
            max = max.max(Some(count));
        }
    }
    max
}

fn max_count_after_word(tokens: &[&str], word: &str) -> Option<usize> {
    let mut max = None;
    for pair in tokens.windows(2) {
        let token = pair[0].trim_matches(|character: char| !character.is_ascii_alphabetic());
        if token == word
            && let Ok(count) = pair[1].parse::<usize>()
        {
            max = max.max(Some(count));
        }
    }
    max
}

fn node_reported_count(lower: &str, label: &str) -> Option<usize> {
    let hash_prefix = format!("# {label} ");
    let info_prefix = format!("ℹ {label} ");
    let plain_prefix = format!("{label} ");
    lower
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line
                .strip_prefix(&hash_prefix)
                .or_else(|| line.strip_prefix(&info_prefix))
                .or_else(|| line.strip_prefix(&plain_prefix))?;
            rest.split_whitespace().next()?.parse::<usize>().ok()
        })
        .max()
}

/// Runs one declared command through the bounded verifier environment.
pub(crate) fn execute_declared_command(
    command: &NormalizedVerifyCommand,
    root: &Path,
    offline: bool,
) -> CommandRun {
    let outcome =
        match verifier_env::run_structured_for_verify_with_profile(command, root, None, offline) {
            Ok(outcome) => outcome,
            Err(err) => {
                return CommandRun {
                    status: "failed",
                    exit_code: None,
                    outcome: Err(format!("failed to run declared verify command: {err}")),
                };
            }
        };
    let formatted = verifier_env::format_verify_outcome(&outcome);
    let exit_code = parse_exit_code(outcome.status.as_deref());
    match outcome.kind {
        BashOutcomeKind::Success => CommandRun {
            status: "passed",
            exit_code: exit_code.or(Some(0)),
            outcome: Ok(formatted),
        },
        BashOutcomeKind::CommandFailed => CommandRun {
            status: "failed",
            exit_code,
            outcome: Err(format!("command failed: {}\n{formatted}", command.as_str())),
        },
        BashOutcomeKind::Timeout => CommandRun {
            status: "timed_out",
            exit_code: None,
            outcome: Err(format!(
                "command timed out: {}\n{formatted}",
                outcome.summary
            )),
        },
        BashOutcomeKind::Blocked | BashOutcomeKind::Cancelled => CommandRun {
            status: "not_run",
            exit_code: None,
            outcome: Err(format!(
                "verify command not run: {}\n{formatted}",
                outcome.summary
            )),
        },
    }
}

fn parse_exit_code(status: Option<&str>) -> Option<i32> {
    status
        .and_then(|value| value.trim().strip_prefix("exit status: "))
        .and_then(|value| value.trim().parse().ok())
}

/// Whether `output` says `0 tests` as a number token, not as part of `10 tests`.
pub(crate) fn contains_zero_tests(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut from = 0;
    while let Some(relative) = lower[from..].find("0 tests") {
        let position = from + relative;
        let boundary = position == 0 || !bytes[position - 1].is_ascii_digit();
        if boundary {
            return true;
        }
        from = position + 1;
    }
    false
}

/// Detects a successful run of a known test runner that executed zero tests.
#[cfg(test)]
pub(crate) fn zero_test_reason(command: &str, output: &str) -> Option<String> {
    match check_test_count(command, output) {
        TestCountCheck::ZeroTests(reason) => Some(reason),
        TestCountCheck::NotRunner | TestCountCheck::Passed | TestCountCheck::CannotCheck(_) => None,
    }
}

/// One shared test-path classifier for both the baseline and the completion
/// projection.
pub(crate) fn is_test_path(path: &str) -> bool {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    let components = lower.split('/').collect::<Vec<_>>();
    if components.iter().any(|component| {
        matches!(
            *component,
            "test" | "tests" | "__tests__" | "spec" | "specs"
        )
    }) {
        return true;
    }
    lower.rsplit('/').next().is_some_and(|name| {
        name.starts_with("test_")
            || name.ends_with("_test.rs")
            || name.ends_with("_tests.rs")
            || name.ends_with("_test.go")
            || name.ends_with("_test.py")
            || name == "conftest.py"
            || name.contains(".test.")
            || name.contains(".spec.")
            || name.ends_with("_spec.rb")
    })
}

/// Stable digest of the non-test baseline diff list (paths plus fingerprints),
/// stored in the baseline event instead of the full list.
pub(crate) fn non_test_diff_hash(entries: &BTreeMap<String, String>) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (path, fingerprint) in entries {
        for part in [path.as_bytes(), b"=", fingerprint.as_bytes(), b"\n"] {
            for byte in part {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
    }
    format!("{hash:016x}")
}

fn configured_event_present(eval_events_path: Option<&Path>) -> bool {
    let events = eval_events::terminal_report::read_events(eval_events_path);
    let boundary = latest_boundary(&events, true);
    events[boundary..]
        .iter()
        .any(|event| event.get("event").and_then(Value::as_str) == Some(EVENT_CONFIGURED))
}

fn ensure_configured_event(config: &Config) {
    let declared = &config.field_sources.declared_verify;
    if !declared.is_active() {
        return;
    }
    let Some(path) = config.eval_events_path.as_deref() else {
        return;
    };
    if configured_event_present(Some(path)) {
        return;
    }
    let mut event = json!({
        "event": "declared_verify_configured",
        "commands": declared.commands.clone(),
        "source": declared.source.clone(),
    });
    if let Some(inference) = declared.suppressed_inference {
        event["profile_inference_suppressed"] = json!(inference.profile);
        event["profile_inference_suppressed_source"] = json!(inference.source.as_str());
    }
    eval_events::emit(Some(path), event);
}

fn latest_boundary(events: &[Value], include_tui_command: bool) -> usize {
    events
        .iter()
        .rposition(|event| match event.get("event").and_then(Value::as_str) {
            Some("run_start" | "resume_start") => true,
            Some("tui_command_start") => include_tui_command,
            _ => false,
        })
        .map(|index| index + 1)
        .unwrap_or(0)
}

fn latest_event_after_boundary(
    eval_events_path: Option<&Path>,
    name: &str,
    include_tui_command: bool,
) -> Option<Value> {
    let events = eval_events::terminal_report::read_events(eval_events_path);
    let boundary = latest_boundary(&events, include_tui_command);
    events[boundary..]
        .iter()
        .rev()
        .find(|event| event.get("event").and_then(Value::as_str) == Some(name))
        .cloned()
}

/// Runs each declared command once, returning its result records and failures.
fn run_declared_commands(config: &Config) -> (Vec<CommandResult>, Vec<(String, String)>) {
    let declared = &config.field_sources.declared_verify;
    let mut results = Vec::new();
    let mut failures = Vec::new();
    for command in &declared.commands {
        let normalized = match crate::planner::verify::normalize_verify_command(command) {
            Ok(normalized) => normalized,
            Err(error) => {
                results.push(result(command, "failed", None));
                failures.push((command.clone(), error.to_string()));
                continue;
            }
        };
        let run = execute_declared_command(&normalized, &config.workspace_root, config.offline);
        let mut record = run.result(normalized.as_str());
        let mut reason = run.outcome.as_ref().err().cloned();
        if reason.is_none()
            && let Ok(output) = run.outcome.as_ref()
        {
            match check_test_count(normalized.as_str(), output) {
                TestCountCheck::ZeroTests(failure) => {
                    record.status = "failed".to_string();
                    record.note = Some(failure.clone());
                    reason = Some(failure);
                }
                TestCountCheck::CannotCheck(note) => {
                    record.status = "not_recorded".to_string();
                    record.note = Some(note);
                }
                TestCountCheck::NotRunner | TestCountCheck::Passed => {}
            }
        }
        if let Some(reason) = reason {
            failures.push((normalized.as_str().to_string(), reason));
        }
        results.push(record);
    }
    (results, failures)
}

fn all_configured_commands_passed(results: &[CommandResult], configured: &[String]) -> bool {
    !configured.is_empty()
        && configured.iter().all(|command| {
            results
                .iter()
                .any(|result| result.command.trim() == command.trim() && result.status == "passed")
        })
}

fn result_cannot_be_checked(result: &CommandResult) -> bool {
    result.status == "not_recorded"
        && result
            .note
            .as_deref()
            .is_some_and(|note| note.starts_with("cannot be checked"))
}

fn results_are_only_cannot_be_checked(results: &[CommandResult], configured: &[String]) -> bool {
    !results.is_empty()
        && results.iter().any(result_cannot_be_checked)
        && results
            .iter()
            .all(|result| result.status == "passed" || result_cannot_be_checked(result))
        && configured.iter().all(|command| {
            results
                .iter()
                .any(|result| result.command.trim() == command.trim())
        })
}

fn event_results(event: &Value) -> Vec<crate::eval_events::DeclaredVerifyResult> {
    event
        .get("verify_command_results")
        .map(crate::eval_events::declared_verify_results_from_value)
        .unwrap_or_default()
}

fn event_only_cannot_be_checked(
    results: &[crate::eval_events::DeclaredVerifyResult],
    configured: &[String],
) -> bool {
    !results.is_empty()
        && results.iter().any(|result| {
            result.status == "not_recorded" && result.note.starts_with("cannot be checked")
        })
        && results.iter().all(|result| {
            result.status == "passed"
                || (result.status == "not_recorded" && result.note.starts_with("cannot be checked"))
        })
        && configured.iter().all(|command| {
            results
                .iter()
                .any(|result| result.command.trim() == command.trim())
        })
}

fn evaluate_1514_veto(
    root: &Path,
    tree_mark: Option<&str>,
    results: &[CommandResult],
) -> VetoDecision {
    let _ = (root, tree_mark, results);
    // #1514 has not landed in this branch: it cannot decide, so no
    // verified-trustworthy mark exists and the projection cannot become full.
    VetoDecision {
        status: "cannot_decide",
        verified_mark: None,
    }
}

fn emit_result(
    eval_events_path: Option<&Path>,
    results: &[CommandResult],
    tree_mark: Option<String>,
    veto: &VetoDecision,
    tree_stable: bool,
    rerun: bool,
    report_ok: bool,
) {
    if results.is_empty() {
        return;
    }
    let commands = results
        .iter()
        .map(|result| result.command.clone())
        .collect::<Vec<_>>();
    let source = results
        .first()
        .map(|result| result.source.clone())
        .unwrap_or_default();
    let commands_passed = results.iter().all(|result| result.status == "passed");
    let mut event = json!({
        "event": "declared_verify_result",
        "commands": commands,
        "source": source,
        "verify_command_results": results,
        "commands_passed": commands_passed,
        "report_ok": report_ok,
        "tree_mark": tree_mark,
        "tree_stable": tree_stable,
        "veto": veto.status,
        "rerun": rerun,
    });
    if let Some(mark) = &veto.verified_mark {
        event["verified_mark"] = json!(mark);
    }
    eval_events::emit(eval_events_path, event);
}

/// Records one declared verification attempt as an additive event.
pub(crate) fn record_attempt(
    eval_events_path: Option<&Path>,
    root: &Path,
    results: &[CommandResult],
    report_ok: bool,
) {
    if results.is_empty() {
        return;
    }
    let tree_mark = workspace_progress::declared_tree_mark(root);
    let veto = evaluate_1514_veto(root, tree_mark.as_deref(), results);
    emit_result(
        eval_events_path,
        results,
        tree_mark,
        &veto,
        true,
        false,
        report_ok,
    );
}

/// Runs the baseline once before the first provider call (evidence only).
pub(crate) fn startup(config: &Config) {
    if matches!(
        config.action,
        Action::Prompt(_)
            | Action::PlanRun(_)
            | Action::RunPlan(_)
            | Action::UltraPlanRun(_)
            | Action::RunUltraPlan(_)
    ) {
        crate::minimal_loop::evidence::run_attribution::begin(config);
    }
    let declared = &config.field_sources.declared_verify;
    if !declared.is_active() {
        return;
    }
    ensure_configured_event(config);
    if let Some(inference) = declared.suppressed_inference {
        eprintln!(
            "profile_inference_suppressed: {} (that profile's checks are not run)",
            inference.profile
        );
    }
    if matches!(config.action, Action::Repl) {
        // The REPL runs the baseline per request after Gate 1 approval.
        return;
    }
    let Some(path) = config.eval_events_path.as_deref() else {
        let _ = run_declared_commands(config);
        return;
    };
    if latest_event_after_boundary(Some(path), EVENT_BASELINE, false).is_some() {
        return;
    }
    record_baseline_event(config, path);
}

/// Runs the baseline once for a REPL request after Gate 1 approval and before
/// the first provider call.
pub(crate) fn run_repl_baseline(config: &Config) {
    crate::minimal_loop::evidence::run_attribution::begin(config);
    if !config.field_sources.declared_verify.is_active() {
        return;
    }
    ensure_configured_event(config);
    let Some(path) = config.eval_events_path.as_deref() else {
        let _ = run_declared_commands(config);
        return;
    };
    if latest_event_after_boundary(Some(path), EVENT_BASELINE, true).is_some() {
        return;
    }
    record_baseline_event(config, path);
}

fn record_baseline_event(config: &Config, path: &Path) {
    let declared = &config.field_sources.declared_verify;
    let (results, failures) = run_declared_commands(config);
    let commands_passed = failures.is_empty() && !results.is_empty();
    let state = workspace_progress::declared_tree_state(&config.workspace_root);
    let tree_mark = state.as_ref().map(|(mark, _)| mark.clone());
    let non_test_entries = state
        .as_ref()
        .map(|(_, entries)| {
            entries
                .iter()
                .filter(|(entry, _)| !is_test_path(entry))
                .map(|(entry, fingerprint)| (entry.clone(), fingerprint.clone()))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    let non_test_diff_hash = state
        .as_ref()
        .map(|(_, _)| non_test_diff_hash(&non_test_entries));
    let baseline_unknown = tree_mark.is_none()
        || results.iter().any(|result| {
            matches!(
                result.status.as_str(),
                "timed_out" | "not_run" | "not_recorded"
            )
        });
    eval_events::emit(
        Some(path),
        json!({
            "event": "declared_verify_baseline",
            "commands": declared.commands.clone(),
            "source": declared.source.clone(),
            "verify_command_results": results,
            "commands_passed": commands_passed,
            "baseline_unknown": baseline_unknown,
            "tree_mark": tree_mark,
            "non_test_diff_hash": non_test_diff_hash,
        }),
    );
}

/// Runs, or records, the declaration at an end-of-run check (R12/R4).
pub(crate) fn finalize_declared<T>(
    config: &Config,
    result: &mut anyhow::Result<T>,
    allow_missing_run: bool,
    include_tui_command: bool,
) {
    if result.is_err() || !config.field_sources.declared_verify.is_active() {
        return;
    }
    let Some(path) = config.eval_events_path.as_deref() else {
        return;
    };
    let latest_event = latest_event_after_boundary(Some(path), EVENT_RESULT, include_tui_command);
    if let Some(event) = latest_event {
        let configured = &config.field_sources.declared_verify.commands;
        let results = event_results(&event);
        let all_passed = event
            .get("commands_passed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && all_configured_commands_passed(
                &results
                    .iter()
                    .map(|result| CommandResult {
                        command: result.command.clone(),
                        exit_code: result.exit_code,
                        status: result.status.clone(),
                        source: result.source.clone(),
                        note: (!result.note.is_empty()).then(|| result.note.clone()),
                    })
                    .collect::<Vec<_>>(),
                configured,
            );
        let tree_stable = event
            .get("tree_stable")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if !all_passed {
            if event_only_cannot_be_checked(&results, configured) {
                return;
            }
            *result = Err(anyhow::anyhow!("declared verification failed"));
            return;
        }
        if !tree_stable {
            return;
        }
        let original_report_ok = event
            .get("report_ok")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let recorded_mark = event
            .get("tree_mark")
            .and_then(Value::as_str)
            .filter(|mark| !mark.is_empty())
            .map(ToOwned::to_owned);
        let current_state = workspace_progress::declared_tree_state(&config.workspace_root);
        let Some((current_mark, _)) = current_state else {
            return;
        };
        if recorded_mark.as_deref() == Some(current_mark.as_str()) {
            return;
        }
        if event.get("rerun").and_then(Value::as_bool).unwrap_or(false) {
            return;
        }
        let (results, failures) = run_declared_commands(config);
        let after_state = workspace_progress::declared_tree_state(&config.workspace_root);
        let after_mark = after_state.as_ref().map(|(mark, _)| mark.clone());
        let stable = after_mark.as_deref() == Some(current_mark.as_str());
        let veto = evaluate_1514_veto(&config.workspace_root, after_mark.as_deref(), &results);
        emit_result(
            Some(path),
            &results,
            after_mark,
            &veto,
            stable,
            true,
            original_report_ok && failures.is_empty(),
        );
        if let Some((_, reason)) = failures.first() {
            *result = Err(anyhow::anyhow!(
                "declared verification failed after rerun: {reason}"
            ));
            return;
        }
        if !all_configured_commands_passed(&results, configured)
            && !results_are_only_cannot_be_checked(&results, configured)
        {
            *result = Err(anyhow::anyhow!("declared verification failed after rerun"));
        }
        return;
    }
    if !allow_missing_run {
        return;
    }
    let (results, failures) = run_declared_commands(config);
    let tree_mark = workspace_progress::declared_tree_mark(&config.workspace_root);
    let veto = evaluate_1514_veto(&config.workspace_root, tree_mark.as_deref(), &results);
    emit_result(
        Some(path),
        &results,
        tree_mark,
        &veto,
        true,
        false,
        failures.is_empty(),
    );
    if let Some((_, reason)) = failures.first() {
        *result = Err(anyhow::anyhow!("declared verification failed: {reason}"));
        return;
    }
    if !all_configured_commands_passed(&results, &config.field_sources.declared_verify.commands)
        && !results_are_only_cannot_be_checked(
            &results,
            &config.field_sources.declared_verify.commands,
        )
    {
        *result = Err(anyhow::anyhow!("declared verification failed"));
    }
}

/// Process-level run end for direct `--prompt` and `--ultra-plan-run`.
pub(crate) fn finalize_run<T>(config: &Config, result: &mut anyhow::Result<T>) {
    if !matches!(config.action, Action::Prompt(_) | Action::UltraPlanRun(_)) {
        return;
    }
    finalize_declared(config, result, true, false);
}

/// Per-command REPL run end. Only `/ultra-plan-run` must fail when the
/// declaration is active but the command produced no declared result event.
pub(crate) fn finalize_command<T>(
    config: &Config,
    result: &mut anyhow::Result<T>,
    ultra_plan_run: bool,
) {
    let was_ok = result.is_ok();
    finalize_declared(config, result, false, true);
    if ultra_plan_run
        && was_ok
        && result.is_ok()
        && config.field_sources.declared_verify.is_active()
        && latest_event_after_boundary(config.eval_events_path.as_deref(), EVENT_RESULT, true)
            .is_none()
    {
        *result = Err(anyhow::anyhow!(
            "declared verification failed: no declared verification result"
        ));
    }
}

/// Runs the declaration at the UltraPlan/REPL final acceptance check (R9/R12).
pub(crate) fn apply_ultra_final_check(
    config: &Config,
    report: &mut VerificationReport,
) -> anyhow::Result<Option<String>> {
    let declared = &config.field_sources.declared_verify;
    if !declared.is_active() {
        return Ok(None);
    }
    ensure_configured_event(config);
    let (results, failures) = run_declared_commands(config);
    let mut first_failure = None;
    for (command, reason) in failures {
        if first_failure.is_none() {
            first_failure = Some(reason.clone());
        }
        report.push_command_failure(command, reason);
    }
    let tree_mark = workspace_progress::declared_tree_mark(&config.workspace_root);
    let veto = evaluate_1514_veto(&config.workspace_root, tree_mark.as_deref(), &results);
    emit_result(
        config.eval_events_path.as_deref(),
        &results,
        tree_mark,
        &veto,
        true,
        false,
        report.is_pass(),
    );
    Ok(first_failure)
}

/// Adds additive declaration fields to terminal events only when non-empty, so
/// runs without a declaration keep byte-identical events.
pub(crate) fn decorate_terminal_event(event: &mut Value, projection: &CompletionProjection) {
    if !projection.profile_inference_suppressed.is_empty() {
        event["profile_inference_suppressed"] = json!(projection.profile_inference_suppressed);
    }
    if !projection.declared_verify_commands.is_empty() {
        event["declared_verify_commands"] = json!(projection.declared_verify_commands);
    }
    if !projection.declared_verify_results.is_empty() {
        event["verify_command_results"] = json!(
            projection
                .declared_verify_results
                .iter()
                .map(|result| {
                    let mut item = json!({
                        "command": result.command,
                        "exit_code": result.exit_code,
                        "status": result.status,
                        "source": result.source,
                    });
                    if !result.note.is_empty() {
                        item["note"] = json!(result.note);
                    }
                    item
                })
                .collect::<Vec<_>>()
        );
    }
    if !projection.declared_verify_verified_mark.is_empty() {
        event["verified_mark"] = json!(projection.declared_verify_verified_mark);
    }
    if !projection.declared_verify_note.is_empty() {
        event["declared_verify_note"] = json!(projection.declared_verify_note);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser;
    use serde_json::{Value, json};

    use super::*;
    use crate::cli::Cli;
    use crate::config::Config;

    #[test]
    fn configured_event_records_normalized_command_and_suppressed_profile() {
        let root = tempfile::tempdir().unwrap();
        let mut config = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--no-preset",
            "--cwd",
            root.path().to_str().unwrap(),
            "--provider",
            "ollama",
            "--model",
            "m",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "m",
            "--verify-cmd",
            "cargo   test",
            "--prompt",
            "Build a Next.js app",
        ]))
        .unwrap();
        let events_path = root.path().join("events.jsonl");
        config.eval_events_path = Some(events_path.clone());

        ensure_configured_event(&config);

        let events = crate::eval_events::terminal_report::read_events(Some(&events_path));
        let configured = events
            .iter()
            .find(|event| event.get("event").and_then(Value::as_str) == Some(EVENT_CONFIGURED))
            .expect("configured event");
        assert_eq!(configured["commands"], json!(["cargo test"]));
        assert_eq!(
            configured.get("source").and_then(Value::as_str),
            Some("flag")
        );
        assert_eq!(
            configured
                .get("profile_inference_suppressed")
                .and_then(Value::as_str),
            Some("nextjs")
        );
    }

    #[test]
    fn zero_test_output_requires_a_number_boundary() {
        assert!(contains_zero_tests("Tests: 0 tests passed"));
        assert!(contains_zero_tests("0 tests"));
        assert!(contains_zero_tests("running 0 tests"));
        assert!(!contains_zero_tests("Tests: 10 tests passed"));
        assert!(!contains_zero_tests("100 tests"));
        assert!(!contains_zero_tests("20 tests failed"));
    }

    #[test]
    fn known_test_runners_reject_success_with_zero_tests_only() {
        assert_eq!(
            check_test_count("cargo test", "running 0 tests\n\ntest result: ok. 0 passed"),
            TestCountCheck::ZeroTests(
                "declared verify command ran zero tests: cargo test".to_string()
            )
        );
        assert_eq!(
            check_test_count(
                "cargo test",
                "running 1 test\n\ntest result: ok. 1 passed; 0 failed\n\nrunning 0 tests\n\ntest result: ok. 0 passed"
            ),
            TestCountCheck::Passed
        );
        assert!(matches!(
            check_test_count("cargo test", "test result: ok"),
            TestCountCheck::CannotCheck(_)
        ));
        assert_eq!(
            check_test_count("pytest -q", "collected 0 items"),
            TestCountCheck::ZeroTests(
                "declared verify command ran zero tests: pytest -q".to_string()
            )
        );
        assert_eq!(
            check_test_count("pytest -q", "1 passed in 0.01s"),
            TestCountCheck::Passed
        );
        assert!(matches!(
            check_test_count("pytest -q", "collected 2 items"),
            TestCountCheck::CannotCheck(_)
        ));
        assert!(matches!(
            check_test_count("pytest -q", "finished"),
            TestCountCheck::CannotCheck(_)
        ));
        assert_eq!(
            check_test_count("go test ./...", "? pkg [no test files]"),
            TestCountCheck::ZeroTests(
                "declared verify command ran zero tests: go test ./...".to_string()
            )
        );
        assert_eq!(
            check_test_count("go test ./...", "ok pkg 0.1s"),
            TestCountCheck::Passed
        );
        assert_eq!(
            check_test_count("go test ./...", "ok a 0.1s\nok b 0.2s [no tests to run]"),
            TestCountCheck::Passed
        );
        assert!(matches!(
            check_test_count("go test ./...", "build succeeded"),
            TestCountCheck::CannotCheck(_)
        ));
        assert_eq!(
            check_test_count("node --test", "# tests 0\n# pass 0"),
            TestCountCheck::ZeroTests(
                "declared verify command ran zero tests: node --test".to_string()
            )
        );
        assert_eq!(
            check_test_count("node --test", "# tests 10\n# pass 10"),
            TestCountCheck::Passed
        );
        assert!(matches!(
            check_test_count("node --test", "finished"),
            TestCountCheck::CannotCheck(_)
        ));
        assert!(zero_test_reason("python3 script.py", "no tests ran").is_none());
        assert!(zero_test_reason("python3 script.py", "0 tests").is_none());
        assert!(zero_test_failure("npm test", "0 tests").is_some());
        assert!(zero_test_failure("npm test", "10 tests passed").is_none());
    }

    #[test]
    fn all_skipped_or_ignored_tests_never_count_as_passed() {
        assert_eq!(
            check_test_count(
                "cargo test",
                "running 3 tests\ntest result: ok. 0 passed; 0 failed; 3 ignored; 0 measured; 0 filtered out"
            ),
            TestCountCheck::ZeroTests(
                "declared verify command ran zero tests: cargo test".to_string()
            )
        );
        assert_eq!(
            check_test_count("pytest -q", "collected 3 items\n\n3 skipped in 0.01s"),
            TestCountCheck::ZeroTests(
                "declared verify command ran zero tests: pytest -q".to_string()
            )
        );
        assert_eq!(
            check_test_count("node --test", "# tests 3\n# pass 0\n# fail 0\n# skipped 3"),
            TestCountCheck::ZeroTests(
                "declared verify command ran zero tests: node --test".to_string()
            )
        );
        assert_eq!(
            check_test_count("pytest -q", "2 passed, 1 skipped in 0.05s"),
            TestCountCheck::Passed
        );
    }

    #[test]
    fn python_unittest_is_a_recognized_runner() {
        assert_eq!(
            check_test_count("python -m unittest", "Ran 0 tests in 0.000s\n\nOK"),
            TestCountCheck::ZeroTests(
                "declared verify command ran zero tests: python -m unittest".to_string()
            )
        );
        assert_eq!(
            check_test_count("python3 -m unittest", "Ran 3 tests in 0.010s\n\nOK"),
            TestCountCheck::Passed
        );
        assert_eq!(
            check_test_count(
                "python -m unittest",
                "Ran 3 tests in 0.010s\n\nOK (skipped=3)"
            ),
            TestCountCheck::ZeroTests(
                "declared verify command ran zero tests: python -m unittest".to_string()
            )
        );
        assert!(matches!(
            check_test_count("python -m unittest", "finished"),
            TestCountCheck::CannotCheck(_)
        ));
    }

    #[test]
    fn truncated_runner_output_is_cannot_be_checked_never_zero() {
        let truncated = "[commandagent: verifier output truncated at 24000 bytes]";
        for (command, output) in [
            (
                "cargo test",
                format!("running 0 tests\ntest result: ok. 0 passed; 0 failed\n{truncated}"),
            ),
            ("pytest -q", format!("3 skipped\n{truncated}")),
            ("node --test", format!("# tests 0\n# pass 0\n{truncated}")),
            ("npm test", format!("0 tests\n{truncated}")),
            ("python -m unittest", format!("Ran 0 tests\n{truncated}")),
        ] {
            assert!(
                matches!(
                    check_test_count(command, &output),
                    TestCountCheck::CannotCheck(_)
                ),
                "{command}: {output}"
            );
        }
        assert_eq!(
            check_test_count("python3 script.py", truncated),
            TestCountCheck::NotRunner
        );
    }

    #[test]
    fn missing_1514_hook_cannot_issue_a_verified_mark() {
        let decision = evaluate_1514_veto(
            Path::new("."),
            Some("tree-mark"),
            &[result("cargo test", "passed", Some(0))],
        );
        assert_eq!(decision.status, "cannot_decide");
        assert!(decision.verified_mark.is_none());
    }

    #[test]
    fn test_paths_are_classified_by_directory_and_file_name() {
        for test_path in [
            "tests/test_cli.rs",
            "src/app.test.tsx",
            "pkg/foo_spec.rb",
            "pkg/foo_test.go",
            "scripts/foo_test.py",
            "tests/conftest.py",
            "conftest.py",
        ] {
            assert!(is_test_path(test_path), "{test_path}");
        }
        for non_test_path in [
            "src/main.rs",
            "latest/notes.md",
            "src/main.go",
            "src/foo_test.go.bak",
            "scripts/contest.py",
            "src/myconftest.py",
            "src/protobuf.go",
        ] {
            assert!(!is_test_path(non_test_path), "{non_test_path}");
        }
    }

    fn command_config(root: &Path, action_args: &[&str], verify_commands: &[&str]) -> Config {
        let mut args = vec![
            "commandagent",
            "--no-preset",
            "--cwd",
            root.to_str().unwrap(),
            "--provider",
            "ollama",
            "--model",
            "m",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "m",
        ];
        args.extend_from_slice(action_args);
        for command in verify_commands {
            args.push("--verify-cmd");
            args.push(command);
        }
        Config::from_cli(Cli::parse_from(args)).unwrap()
    }

    fn write_marker_script(root: &Path) {
        std::fs::write(
            root.join("write_marker.py"),
            "from pathlib import Path\nPath('marker.txt').write_text('ran')\n",
        )
        .unwrap();
    }

    #[test]
    fn repl_startup_runs_no_declared_command_before_gate_one_approval() {
        let root = tempfile::tempdir().unwrap();
        write_marker_script(root.path());
        let mut config = command_config(root.path(), &[], &["python3 write_marker.py"]);
        config.eval_events_path = Some(root.path().join("events.jsonl"));
        startup(&config);
        assert!(!root.path().join("marker.txt").exists());
        let events =
            crate::eval_events::terminal_report::read_events(config.eval_events_path.as_deref());
        assert!(
            !events.iter().any(|event| {
                event.get("event").and_then(Value::as_str) == Some(EVENT_BASELINE)
            })
        );
    }

    #[test]
    fn direct_prompt_startup_keeps_its_baseline_before_the_first_provider_call() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let root = tempfile::tempdir().unwrap();
        write_marker_script(root.path());
        let mut config = command_config(
            root.path(),
            &["--prompt", "go"],
            &["python3 write_marker.py"],
        );
        config.eval_events_path = Some(root.path().join("events.jsonl"));
        startup(&config);
        assert!(root.path().join("marker.txt").exists());
        let events =
            crate::eval_events::terminal_report::read_events(config.eval_events_path.as_deref());
        assert!(
            events.iter().any(|event| {
                event.get("event").and_then(Value::as_str) == Some(EVENT_BASELINE)
            })
        );
    }

    fn write_result_event(path: &Path, commands: &[&str], results: &[Value], tree_mark: &str) {
        let events = [
            json!({"event": "run_start"}),
            json!({
                "event": "declared_verify_result",
                "commands": commands,
                "source": "declared",
                "verify_command_results": results,
                "commands_passed": results.iter().all(|result| result["status"] == "passed"),
                "report_ok": true,
                "tree_mark": tree_mark,
                "tree_stable": true,
                "veto": "cannot_decide",
                "rerun": false,
            }),
        ];
        std::fs::write(
            path,
            events
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
    }

    #[test]
    fn finalize_requires_a_passed_result_for_every_configured_command() {
        let root = tempfile::tempdir().unwrap();
        let mut config = command_config(
            root.path(),
            &["--prompt", "go"],
            &["python3 one.py", "python3 two.py"],
        );
        let events_path = root.path().join("events.jsonl");
        config.eval_events_path = Some(events_path.clone());
        write_result_event(
            &events_path,
            &["python3 one.py"],
            &[json!({
                "command": "python3 one.py",
                "exit_code": 0,
                "status": "passed",
                "source": "declared",
            })],
            "mark",
        );
        let mut result: anyhow::Result<()> = Ok(());
        finalize_declared(&config, &mut result, false, false);
        assert!(result.is_err(), "missing configured result must fail");
    }

    #[test]
    fn finalize_reruns_the_declaration_once_when_the_tree_changed() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let root = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .arg("init")
            .arg(root.path())
            .status()
            .expect("git init");
        assert!(status.success());
        std::fs::write(
            root.path().join("bump.py"),
            "from pathlib import Path\nPath('runs.txt').open('a').write('x')\n",
        )
        .unwrap();
        let mut config = command_config(root.path(), &["--prompt", "go"], &["python3 bump.py"]);
        let events_path = root.path().join("events.jsonl");
        config.eval_events_path = Some(events_path.clone());
        write_result_event(
            &events_path,
            &["python3 bump.py"],
            &[json!({
                "command": "python3 bump.py",
                "exit_code": 0,
                "status": "passed",
                "source": "declared",
            })],
            "stale-mark",
        );
        let mut result: anyhow::Result<()> = Ok(());
        finalize_declared(&config, &mut result, false, false);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            std::fs::read_to_string(root.path().join("runs.txt")).unwrap(),
            "x"
        );
        let events = crate::eval_events::terminal_report::read_events(Some(&events_path));
        assert!(
            events.iter().any(|event| {
                event.get("event").and_then(Value::as_str) == Some(EVENT_RESULT)
                    && event.get("rerun").and_then(Value::as_bool) == Some(true)
            }),
            "{events:?}"
        );
        let mut second: anyhow::Result<()> = Ok(());
        finalize_declared(&config, &mut second, false, false);
        assert!(second.is_ok(), "{second:?}");
        assert_eq!(
            std::fs::read_to_string(root.path().join("runs.txt")).unwrap(),
            "x",
            "at most one rerun"
        );
    }

    #[test]
    fn cannot_be_checked_does_not_fail_the_run_but_never_passes() {
        let root = tempfile::tempdir().unwrap();
        let mut config = command_config(root.path(), &["--prompt", "go"], &["cargo test"]);
        let events_path = root.path().join("events.jsonl");
        config.eval_events_path = Some(events_path.clone());
        write_result_event(
            &events_path,
            &["cargo test"],
            &[json!({
                "command": "cargo test",
                "exit_code": 0,
                "status": "not_recorded",
                "source": "declared",
                "note": "cannot be checked: cargo test output did not report a test count for `cargo test`",
            })],
            "mark",
        );
        let mut result: anyhow::Result<()> = Ok(());
        finalize_declared(&config, &mut result, false, false);
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn finalize_command_fails_ultra_plan_run_without_a_declared_result() {
        let root = tempfile::tempdir().unwrap();
        let mut config = command_config(root.path(), &[], &["python3 verify.py"]);
        let events_path = root.path().join("events.jsonl");
        std::fs::write(&events_path, "{\"event\":\"run_start\"}\n").unwrap();
        config.eval_events_path = Some(events_path);
        let mut result: anyhow::Result<()> = Ok(());
        finalize_command(&config, &mut result, true);
        assert!(result.is_err(), "{result:?}");
    }

    #[test]
    fn finalize_command_keeps_other_commands_successful_without_a_declared_result() {
        let root = tempfile::tempdir().unwrap();
        let mut config = command_config(root.path(), &[], &["python3 verify.py"]);
        let events_path = root.path().join("events.jsonl");
        std::fs::write(&events_path, "{\"event\":\"run_start\"}\n").unwrap();
        config.eval_events_path = Some(events_path);
        let mut result: anyhow::Result<()> = Ok(());
        finalize_command(&config, &mut result, false);
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn ultra_final_check_returns_the_first_declared_failure() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("fail.py"), "import sys\nsys.exit(1)\n").unwrap();
        let mut config = command_config(root.path(), &["--prompt", "go"], &["python3 fail.py"]);
        config.eval_events_path = Some(root.path().join("events.jsonl"));
        let mut report = VerificationReport::pass();
        let failure = apply_ultra_final_check(&config, &mut report).unwrap();
        assert!(failure.is_some(), "{failure:?}");
        assert!(!report.is_pass());
    }

    #[test]
    fn tree_state_tracks_workspace_entries_and_excludes_runtime_state() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let status = std::process::Command::new("git")
            .arg("init")
            .arg(root)
            .status()
            .expect("git init");
        assert!(status.success());
        std::fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();
        std::fs::create_dir_all(root.join(".commandagent")).unwrap();
        std::fs::write(root.join(".commandagent/state.json"), "{}\n").unwrap();

        let (mark, entries) =
            crate::minimal_loop::loop_run::workspace_progress::declared_tree_state(root)
                .expect("tree state");
        assert!(entries.contains_key("main.rs"), "{entries:?}");
        assert!(
            !entries.keys().any(|path| path.starts_with(".commandagent")),
            "{entries:?}"
        );
        assert_eq!(
            crate::minimal_loop::loop_run::workspace_progress::declared_tree_mark(root).as_deref(),
            Some(mark.as_str())
        );

        std::fs::write(root.join("main.rs"), "fn main() { println!(\"x\"); }\n").unwrap();
        assert_ne!(
            crate::minimal_loop::loop_run::workspace_progress::declared_tree_mark(root).as_deref(),
            Some(mark.as_str())
        );
    }
}
