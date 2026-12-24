//! Lightweight user-declared verification (Issue #1515).
//!
//! The declaration lives on `ConfigFieldSources` and is fixed at startup. This
//! leaf builds session-local contract views, executes declared commands with
//! the existing bounded verifier environment, records their per-command
//! results, and decides the declared verification outcome.

use std::path::Path;

use serde_json::{Value, json};

use crate::config::{Action, Config};
use crate::eval_events;
use crate::minimal_loop::completion::CompletionContract;
use crate::minimal_loop::dependency_setup::NodeDependencySetupAuthority;
use crate::minimal_loop::loop_run::{RunSessionOptions, RunSessionScope};
use crate::minimal_loop::verifier_env;
use crate::planner::verify::{NormalizedVerifyCommand, VerificationReport};
use crate::tools::bash::BashOutcomeKind;

pub(crate) const EVENT_CONFIGURED: &str = "declared_verify_configured";
pub(crate) const EVENT_RESULT: &str = "declared_verify_result";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct CommandResult {
    pub command: String,
    pub exit_code: Option<i32>,
    pub status: String,
    pub source: String,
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
        }
    }
}

fn declaration_visible(options: &RunSessionOptions) -> bool {
    options.scope == RunSessionScope::MinimalLoop
        && options.final_repair.is_none()
        && options.contract_runtime_enabled()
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
    if let Some(path) = config.eval_events_path.as_deref() {
        eval_events::emit(
            Some(path),
            json!({
                "event": "declared_verify_configured",
                "commands": declared.commands.clone(),
                "source": declared.source.clone(),
            }),
        );
    }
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

/// Reads the latest declaration configured for the session's event stream.
pub(crate) fn configured_commands(eval_events_path: Option<&Path>) -> Option<Vec<String>> {
    let events = eval_events::terminal_report::read_events(eval_events_path);
    let event = events
        .iter()
        .rev()
        .find(|event| event.get("event").and_then(Value::as_str) == Some(EVENT_CONFIGURED))?;
    let commands = event
        .get("commands")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<Vec<_>>();
    (!commands.is_empty()).then_some(commands)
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
    eval_events_path: Option<&Path>,
) -> (
    VerificationReport,
    Vec<crate::minimal_loop::build_verifier::BuildVerifierLifecycleObservation>,
    Vec<CommandResult>,
) {
    let declared = configured_commands(eval_events_path)
        .filter(|commands| contract_covers_declaration(contract, commands));
    match declared.as_deref() {
        Some(commands) => contract.verify_with_goal_observed_with_setup_authority_and_declared(
            root,
            goal,
            setup_authority,
            offline,
            commands,
        ),
        None => {
            let (report, lifecycles) = contract.verify_with_goal_observed_with_setup_authority(
                root,
                goal,
                setup_authority,
                offline,
            );
            (report, lifecycles, Vec::new())
        }
    }
}

pub(crate) fn result(command: &str, status: &str, exit_code: Option<i32>) -> CommandResult {
    CommandResult {
        command: command.to_string(),
        exit_code,
        status: status.to_string(),
        source: "declared".to_string(),
    }
}

/// Executes one declared command and records its result. A zero-test success
/// is reported as a failed declared verification.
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
        let failure = if recorded_command.contains("npm") && contains_zero_tests(output) {
            Some("Node 0 tests rejected".to_string())
        } else {
            zero_test_reason(recorded_command, output)
        };
        if let Some(reason) = failure {
            result.status = "failed".to_string();
            results.push(result);
            return Err(reason);
        }
    }
    results.push(result);
    run.outcome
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
pub(crate) fn zero_test_reason(command: &str, output: &str) -> Option<String> {
    let command_lower = command.to_ascii_lowercase();
    let lower = output.to_ascii_lowercase();
    let zero = if command_lower.contains("cargo test") {
        let counts = lower
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                let rest = line.strip_prefix("running ")?;
                let number = rest.strip_suffix(" tests")?.trim();
                number.parse::<usize>().ok()
            })
            .collect::<Vec<_>>();
        !counts.is_empty() && counts.iter().all(|count| *count == 0)
    } else if command_lower.contains("go test") {
        (lower.contains("[no test files]")
            && !lower
                .lines()
                .any(|line| line.trim_start().starts_with("ok "))
            && !lower.contains("=== run")
            && !lower.contains("--- pass"))
            || (lower.contains("no tests to run")
                && !lower.contains("=== run")
                && !lower.contains("--- pass"))
    } else if command_lower.contains("pytest") || command_lower.contains("py.test") {
        lower.contains("no tests ran")
            || lower.contains("ran 0 tests")
            || lower.contains("collected 0 items")
    } else if command_lower.contains("node --test") {
        lower.lines().any(|line| {
            let line = line.trim();
            line == "# tests 0"
                || line.starts_with("# tests 0 ")
                || line == "ℹ tests 0"
                || line.starts_with("ℹ tests 0 ")
                || line == "tests 0"
        })
    } else {
        false
    };
    zero.then(|| format!("declared verify command ran zero tests: {command}"))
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
    let tree_mark = crate::minimal_loop::loop_run::workspace_progress::declared_tree_mark(root);
    let veto = trust_veto_status();
    emit_result(eval_events_path, results, tree_mark, veto, report_ok);
}

/// #1514 veto hook. Until #1514 lands, no verification may be trusted.
fn trust_veto_status() -> &'static str {
    "cannot_decide"
}

fn emit_result(
    eval_events_path: Option<&Path>,
    results: &[CommandResult],
    tree_mark: Option<String>,
    veto: &str,
    report_ok: bool,
) {
    let commands = results
        .iter()
        .map(|result| result.command.clone())
        .collect::<Vec<_>>();
    let source = results
        .first()
        .map(|result| result.source.clone())
        .unwrap_or_default();
    let commands_passed = results.iter().all(|result| result.status == "passed");
    eval_events::emit(
        eval_events_path,
        json!({
            "event": "declared_verify_result",
            "commands": commands,
            "source": source,
            "verify_command_results": results,
            "commands_passed": commands_passed,
            "report_ok": report_ok,
            "tree_mark": tree_mark,
            "veto": veto,
        }),
    );
}

/// Runs the declaration at the UltraPlan/REPL final acceptance check (R9/R12).
///
/// Failures are merged into the final acceptance report so the existing
/// bounded repair loop feeds them back; after the repair budget is used up the
/// run fails normally. Phase and final-repair sessions never see the
/// declaration.
pub(crate) fn apply_ultra_final_check(
    config: &Config,
    report: &mut VerificationReport,
) -> anyhow::Result<()> {
    let declared = &config.field_sources.declared_verify;
    if !declared.is_active() {
        return Ok(());
    }
    let mut results = Vec::new();
    for command in &declared.commands {
        let normalized = crate::planner::verify::normalize_verify_command(command)?;
        let run = execute_declared_command(&normalized, &config.workspace_root, config.offline);
        let mut result = run.result(normalized.as_str());
        let mut reason = run.outcome.as_ref().err().cloned();
        if reason.is_none()
            && let Ok(output) = run.outcome.as_ref()
            && let Some(zero) = zero_test_reason(normalized.as_str(), output)
        {
            result.status = "failed".to_string();
            reason = Some(zero);
        }
        results.push(result);
        if let Some(reason) = reason {
            report.push_command_failure(normalized.as_str().to_string(), reason);
        }
    }
    let tree_mark = crate::minimal_loop::loop_run::workspace_progress::declared_tree_mark(
        &config.workspace_root,
    );
    let veto = trust_veto_status();
    emit_result(
        config.eval_events_path.as_deref(),
        &results,
        tree_mark,
        veto,
        report.is_pass(),
    );
    Ok(())
}

fn event_after_boundary_recorded(eval_events_path: Option<&Path>) -> bool {
    let events = eval_events::terminal_report::read_events(eval_events_path);
    let boundary = events
        .iter()
        .rposition(|event| {
            matches!(
                event.get("event").and_then(Value::as_str),
                Some("run_start" | "tui_command_start" | "resume_start")
            )
        })
        .map(|index| index + 1)
        .unwrap_or(0);
    events[boundary..]
        .iter()
        .any(|event| event.get("event").and_then(Value::as_str) == Some(EVENT_RESULT))
}

/// Ensures a declaration that did not run in the session runs once at the end
/// (R12 user-contract early end). A failing declaration fails the run.
pub(crate) fn finalize_run(config: &Config, result: &mut anyhow::Result<()>) {
    if result.is_err() || !config.field_sources.declared_verify.is_active() {
        return;
    }
    if !matches!(config.action, Action::Prompt(_) | Action::UltraPlanRun(_)) {
        return;
    }
    let Some(path) = config.eval_events_path.as_deref() else {
        return;
    };
    if event_after_boundary_recorded(Some(path)) {
        return;
    }
    let declared = &config.field_sources.declared_verify;
    let mut results = Vec::new();
    let mut failure: Option<String> = None;
    for command in &declared.commands {
        let normalized = match crate::planner::verify::normalize_verify_command(command) {
            Ok(normalized) => normalized,
            Err(error) => {
                failure.get_or_insert_with(|| error.to_string());
                continue;
            }
        };
        let run = execute_declared_command(&normalized, &config.workspace_root, config.offline);
        let mut result = run.result(normalized.as_str());
        let mut reason = run.outcome.as_ref().err().cloned();
        if reason.is_none()
            && let Ok(output) = run.outcome.as_ref()
            && let Some(zero) = zero_test_reason(normalized.as_str(), output)
        {
            result.status = "failed".to_string();
            reason = Some(zero);
        }
        if let Some(reason) = &reason {
            failure.get_or_insert_with(|| reason.clone());
        }
        results.push(result);
    }
    let tree_mark = crate::minimal_loop::loop_run::workspace_progress::declared_tree_mark(
        &config.workspace_root,
    );
    let veto = trust_veto_status();
    emit_result(Some(path), &results, tree_mark, veto, failure.is_none());
    if let Some(reason) = failure {
        *result = Err(anyhow::anyhow!("declared verification failed: {reason}"));
    }
}
