use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::bail;
use serde_json::{Value, json};

use crate::config::{Config, recoverable_tool_error_repeat_limit};
use crate::eval_events;
use crate::eval_events::provider_turn::ExecutionTelemetry;
use crate::mode::ExecutionMode;
use crate::planner::profile::resolve_profile_runtime;
use crate::planner::setup_step_policy;
use crate::planner::verify::{
    RuntimeCommandConnector, RuntimeNormalizedCommand, RuntimeNormalizedCommandSegment,
    VerifyInstallCommandFamily, diagnose_verify_command_in_root,
    normalize_runtime_bash_command_for_boundary, normalize_verify_command,
};
use crate::provider_call::{self, ProviderCallScope};
use crate::providers::ChatClient;
use crate::state::{ConversationMessage, SessionSnapshot, ToolCall};
use crate::tools::args_recovery::recover_tool_arguments;
use crate::tools::bash::BashOutcomeKind;
use crate::tools::path_guard::{normalize_workspace_path, resolve_existing};
use crate::tools::registry::{
    ToolContext, missing_arg_name, recoverable_tool_error, tool_error_kind,
};
use crate::tools::spill_history;
use crate::tools::workspace_scope::bash_decision::notice_for;
use crate::tui::status::UiStatus;
use crate::tui::{InteractionUi, NOOP_UI};

use super::build_verifier::{BuildVerifierLifecycleObservation, BuildVerifierStatus};
use super::compact::{
    CompactionBudgetTracker, CompactionRequest, compact_and_record, compact_session,
    estimate_tokens, estimate_tools_tokens,
};
use super::completion::{CompletionContract, target_implementation_files};
use super::completion_obligation_review::CompletionObligationReview;
use super::dependency_setup::{self, NodeDependencySetupAuthority, NodeDependencySetupStatus};
use super::edit_anchor_recovery::{
    EDIT_ANCHOR_FULL_FILE_WRITE_THRESHOLD, EditAnchorRecoveryState, emit_recovery_event,
};
use super::evidence::{
    BrowserEvidenceSource, RuntimeAcceptanceReport,
    verify_runtime_acceptance_with_browser_source_and_hints,
};
use super::execution_progress::{ExecutionProgress, ExecutionProgressTracker};
use super::import_scan::{format_missing_import_feedback, scan_relative_imports};
use super::post_write_completion::{self, PostWriteCompletionTracker};
use super::prompt::{ToolPromptMode, build_guided_request_messages};
use super::reachability::RepairReachability;
use super::repair_pressure::{
    NO_PROGRESS_FEEDBACK_LIMIT, PressureInputs, PressureLevel, PressureState,
    PressureTerminalReason, READ_ONLY_STAGNATION_REASON, transition,
};
use super::repair_progress::{RepairProgressVerdict, VerificationSignature};
use super::requirement_plan::RequirementPlan;

mod after_tool_completion;
mod bash_work;
mod budget_exhaustion_observation;
#[path = "loop_run/context.rs"]
mod context;
mod contract_outcome;
pub(crate) mod cut_off_reply;
#[path = "loop_run/dangerous_command_limit.rs"]
mod dangerous_command_limit;
pub(crate) use dangerous_command_limit::{
    PlanRunScopeGuard, continue_unless_run_cap_stop, is_run_cap_stop, run_has_stopped,
};
#[path = "loop_run/error.rs"]
mod error;
mod implementation_completion;
#[path = "loop_run/inspect_tool_policy.rs"]
mod inspect_tool_policy;
#[path = "loop_run/low_budget_wrap_up.rs"]
mod low_budget_wrap_up;
mod max_length_guard;
#[path = "loop_run/offline_command_refusal.rs"]
mod offline_command_refusal;
mod output_limit_feedback;
#[path = "loop_run/post_edit_wrap_up.rs"]
mod post_edit_wrap_up;
#[path = "profile_tool_runtime.rs"]
mod profile_tool_runtime;
#[path = "loop_run/provider_transient_retry.rs"]
mod provider_transient_retry;
mod recoverable_tool_errors;
mod repair_start_feedback;
mod repair_turn_observation;
mod requested_artifacts;
pub(crate) use requested_artifacts::extract_requested_artifact_paths;
mod repeat_failure_guard;
#[path = "loop_run/runtime_bash_effects.rs"]
mod runtime_bash_effects;
mod runtime_bash_policy_telemetry;
mod runtime_bash_workspace_policy;
mod short_circuit;
mod stage_wall_clock;
pub(crate) mod workspace_progress;
use contract_outcome::{ContractSite, ContractTransition, map_contract_outcome};
use implementation_completion::ImplementationCompletion;
#[path = "loop_run/state.rs"]
mod state;
use super::repair_target::{RepairFollowThrough, RepairTarget};
use super::stagnation_carryover::{self, EscalationCarryoverHandle};
use super::stagnation_escalation::{ReadOnlyToolRejectionContext, WriteRequiredState};
use context::provider_call_scope_for_options;
pub(crate) use context::{
    ActionNoToolPolicy, CompletionContractPathMerge, CompletionContractVerification,
    ContractEnforcement, PromptArtifactExtraction, RunSessionOptions, RunSessionScope,
    RunSessionStepKind,
};
pub use error::{RunSessionError, RunSessionErrorContext};
use runtime_bash_effects::execute_split_runtime_bash;
use state::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunStopReason {
    AssistantFinal,
    RequiredArtifactsSatisfiedAfterTool,
    CompletionContractSatisfied,
    CompletionContractObservedIncomplete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSessionOutcome {
    pub final_text: String,
    pub stop_reason: RunStopReason,
    pub changed_paths: Vec<String>,
    pub iterations: usize,
    pub tool_calls: usize,
    pub missing_required_paths: Vec<String>,
    pub missing_capabilities: Vec<String>,
    pub missing_evidence: Vec<String>,
    pub missing_obligations: Vec<String>,
    pub verify_attempts: usize,
    pub last_blocking_reason: Option<String>,
    pub last_provider_error: Option<String>,
}

const ARTIFACT_NON_EDIT_STAGNATION_THRESHOLD: usize = 3;
const ARTIFACT_RECOVERY_ATTEMPT_LIMIT: usize = 3;
const VERIFY_REPAIR_NO_EDIT_LIMIT: usize = 1;
/// Issue #1236: a workspace-escape refusal the loop may return to the model. The
/// call still failed and nothing was read or written; only the abort changes.
fn recoverable_workspace_escape(err: &anyhow::Error) -> bool {
    crate::tools::path_guard::recoverable_workspace_path_rejection(err)
        || crate::tools::workspace_scope::paths::is_record_refusal(err)
}
const MALFORMED_NATIVE_TOOL_RETRY_LIMIT: usize = 2;
const COMMAND_TIMEOUT_STRATEGY_FEEDBACK_AT: usize = 2;
const COMMAND_TIMEOUT_LOOP_LIMIT: usize = 3;
const EMPTY_RESPONSE_RECOVERY_EXTRA_ITERATIONS: usize = 3;
const SETUP_SCAFFOLD_COMPLETION_REMAINING_THRESHOLD: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetupScaffoldCompletionTrigger {
    BudgetLow,
    Exhausted,
}

impl SetupScaffoldCompletionTrigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::BudgetLow => "budget_low",
            Self::Exhausted => "exhausted",
        }
    }
}

fn record_time_sink(sinks: &mut Vec<TimeSink>, sink: TimeSink) {
    if sink.duration_ms == 0 {
        return;
    }
    sinks.push(sink);
    sinks.sort_by_key(|b| std::cmp::Reverse(b.duration_ms));
    sinks.truncate(5);
}

fn dominant_time_sink_text(sinks: &[TimeSink]) -> String {
    sinks
        .first()
        .map(|sink| {
            format!(
                "{} `{}` took {} ms",
                sink.kind, sink.label, sink.duration_ms
            )
        })
        .unwrap_or_else(|| "no timed command/provider recorded".to_string())
}

fn command_timeout_similarity_key(message: &str) -> String {
    let command = extract_command_timeout_command(message).unwrap_or_else(|| message.to_string());
    let normalized = command
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if normalized.contains("ls -r") {
        return "ls -R".to_string();
    }
    normalized
        .split(['&', ';', '|'])
        .next()
        .unwrap_or(normalized.as_str())
        .split_whitespace()
        .take(4)
        .collect::<Vec<_>>()
        .join(" ")
}

fn extract_command_timeout_command(message: &str) -> Option<String> {
    let rest = message.strip_prefix("command_timeout: ")?;
    Some(rest.lines().next()?.trim().to_string())
}

fn command_timeout_sink_label(message: &str) -> String {
    let command = extract_command_timeout_command(message).unwrap_or_else(|| "unknown".to_string());
    let lower = command.to_ascii_lowercase();
    if lower.contains("ls -r") {
        if lower.contains("node_modules") || !lower.contains("src/") {
            return "ls -R recurses the workspace and can traverse node_modules; list src/ or specific files instead".to_string();
        }
        return "recursive directory listing is the dominant sink; list the smallest relevant directory instead".to_string();
    }
    format!(
        "command timeout sink: {}",
        eval_events::body_snippet(&command)
    )
}

fn command_timeout_strategy_feedback(message: &str, repeats: usize) -> String {
    format!(
        "Bash command timed out repeatedly (similar timeout #{repeats}). {}. Change strategy now: avoid broad recursive listings, inspect targeted files/directories, or use Read/Glob/Grep for bounded inspection.",
        command_timeout_sink_label(message)
    )
}

fn continue_with_timeout_feedback(session: &mut SessionSnapshot, call: ToolCall, feedback: String) {
    session.messages.push(ConversationMessage::tool_result(
        call.name,
        Some(call.id),
        feedback,
    ));
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RuntimeBashPolicyDecision {
    step_kind: &'static str,
    bash_policy_purpose: &'static str,
    verifier_policy_checked: bool,
    verifier_policy_ok: bool,
    deterministic_verifier_evidence: bool,
    blocked: bool,
    policy_error_kind: &'static str,
    violation_kind: &'static str,
    reason: String,
    normalized_command: Option<String>,
    split_segments: Vec<RuntimeNormalizedCommandSegment>,
    normalization_kind: &'static str,
    normalization_reason: String,
    /// Issue #1238: the verifier's own verdict was the structural dangerous
    /// policy. It is carried here because the verifier normalizes the command
    /// before judging it, so a rejection it makes need not match the raw text.
    structural_dangerous: Option<crate::tools::bash::StructuralRefusal>,
    /// The container answer made for the text that will run.
    bash_access: Option<crate::tools::workspace_scope::bash_decision::BashDecision>,
}

impl RuntimeBashPolicyDecision {
    fn for_step(step_kind: RunSessionStepKind, command: &str, root: &Path) -> Self {
        let verifier_policy_checked = step_kind.requires_verifier_bash_policy();
        if !verifier_policy_checked {
            return Self {
                step_kind: step_kind.as_str(),
                bash_policy_purpose: step_kind.bash_policy_purpose(),
                verifier_policy_checked: false,
                verifier_policy_ok: true,
                deterministic_verifier_evidence: false,
                blocked: false,
                policy_error_kind: "",
                violation_kind: "",
                reason: "runtime Bash is not deterministic verifier evidence".to_string(),
                normalized_command: None,
                split_segments: Vec::new(),
                normalization_kind: "",
                normalization_reason: String::new(),
                structural_dangerous: None,
                bash_access: None,
            };
        }
        let normalized_plan = match normalize_runtime_bash_command_for_boundary(command, root) {
            Ok(plan) => plan,
            Err(err) => {
                let diagnosis = diagnose_verify_command_in_root(command, root);
                let violation = diagnosis
                    .violation
                    .unwrap_or(crate::planner::verify::VerifyCommandViolationKind::Blocked);
                let structural_dangerous = dangerous_command_limit::verifier_refused_structurally(
                    command, &err, &diagnosis,
                );
                let reason = diagnosis.reason.unwrap_or_else(|| err.to_string());
                return Self {
                    step_kind: step_kind.as_str(),
                    bash_policy_purpose: step_kind.bash_policy_purpose(),
                    verifier_policy_checked: true,
                    verifier_policy_ok: false,
                    deterministic_verifier_evidence: false,
                    blocked: true,
                    policy_error_kind: "verify_command_policy_error",
                    violation_kind: violation.as_str(),
                    reason,
                    normalized_command: None,
                    split_segments: Vec::new(),
                    normalization_kind: "",
                    normalization_reason: String::new(),
                    structural_dangerous,
                    bash_access: None,
                };
            }
        };
        let normalized_command = (!normalized_plan.normalization_kind.is_empty()
            || normalized_plan.normalized_command != command.trim())
        .then(|| normalized_plan.normalized_command.clone());
        let reason = if normalized_command.is_some() {
            "runtime Bash admitted as deterministic verifier evidence after mechanical normalization"
        } else {
            "runtime Bash admitted as deterministic verifier evidence"
        };
        Self {
            step_kind: step_kind.as_str(),
            bash_policy_purpose: step_kind.bash_policy_purpose(),
            verifier_policy_checked: true,
            verifier_policy_ok: true,
            deterministic_verifier_evidence: true,
            blocked: false,
            policy_error_kind: "",
            violation_kind: "",
            reason: reason.to_string(),
            normalized_command,
            split_segments: normalized_plan.segments,
            normalization_kind: normalized_plan.normalization_kind,
            normalization_reason: normalized_plan.normalization_reason,
            structural_dangerous: None,
            bash_access: None,
        }
    }
}

fn runtime_bash_policy_decision(
    options: &RunSessionOptions,
    tool_name: &str,
    arguments: &Value,
    root: &Path,
    spill: &crate::tools::output_spill::SpillStore,
) -> Option<RuntimeBashPolicyDecision> {
    if tool_name != "Bash" {
        return None;
    }
    let recovered = recover_tool_arguments(tool_name, arguments.clone());
    let command = recovered.arguments.get("command").and_then(Value::as_str)?;
    let step_kind = options.step_kind.unwrap_or(RunSessionStepKind::Unknown);
    let mut decision = RuntimeBashPolicyDecision::for_step(step_kind, command, root);
    let dirs = spill.allowed_read_dirs();
    if crate::tools::workspace_scope::is_container() {
        runtime_bash_workspace_policy::attach_bash_access(&mut decision, command, root, &dirs);
    }
    Some(runtime_bash_workspace_policy::apply_with_allowed_read_dirs(
        decision, command, root, &dirs,
    ))
}

fn recovered_bash_command(tool_name: &str, arguments: &Value) -> Option<String> {
    if tool_name != "Bash" {
        return None;
    }
    let recovered = recover_tool_arguments(tool_name, arguments.clone());
    recovered
        .arguments
        .get("command")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn set_bash_command(arguments: &mut Value, command: String) {
    if let Some(object) = arguments.as_object_mut() {
        object.insert("command".to_string(), json!(command));
    } else {
        *arguments = json!({ "command": command });
    }
}

fn deterministic_verify_substitute(root: &Path, required_paths: &[String]) -> Option<String> {
    let path = required_paths
        .iter()
        .find(|path| resolve_existing(root, path).is_err())
        .or_else(|| required_paths.first())?;
    crate::tools::path_guard::validate_workspace_relative(path).ok()?;
    let command = format!("test -f {path}");
    normalize_verify_command(&command)
        .ok()
        .map(|command| command.into_string())
}

pub fn run_session(
    client: &mut dyn ChatClient,
    session: &mut SessionSnapshot,
    user_prompt: &str,
    config: &Config,
) -> anyhow::Result<String> {
    run_session_with_required_paths(client, session, user_prompt, &[], config)
}

pub fn run_session_with_required_paths(
    client: &mut dyn ChatClient,
    session: &mut SessionSnapshot,
    user_prompt: &str,
    required_paths: &[String],
    config: &Config,
) -> anyhow::Result<String> {
    run_session_with_required_paths_with_ui(
        client,
        session,
        user_prompt,
        required_paths,
        config,
        &NOOP_UI,
    )
}

pub fn run_session_with_required_paths_with_ui(
    client: &mut dyn ChatClient,
    session: &mut SessionSnapshot,
    user_prompt: &str,
    required_paths: &[String],
    config: &Config,
    ui: &dyn InteractionUi,
) -> anyhow::Result<String> {
    Ok(
        run_session_with_outcome_with_ui(client, session, user_prompt, required_paths, config, ui)?
            .final_text,
    )
}

pub fn run_session_with_outcome_with_ui(
    client: &mut dyn ChatClient,
    session: &mut SessionSnapshot,
    user_prompt: &str,
    required_paths: &[String],
    config: &Config,
    ui: &dyn InteractionUi,
) -> anyhow::Result<RunSessionOutcome> {
    run_session_with_outcome_with_options(
        client,
        session,
        user_prompt,
        required_paths,
        config,
        ui,
        RunSessionOptions::default(),
    )
}

pub(crate) fn run_session_with_outcome_with_options(
    client: &mut dyn ChatClient,
    session: &mut SessionSnapshot,
    user_prompt: &str,
    required_paths: &[String],
    config: &Config,
    ui: &dyn InteractionUi,
    options: RunSessionOptions,
) -> anyhow::Result<RunSessionOutcome> {
    // Issue #1325: freeze Git's tracked paths before any tool of this session runs.
    crate::tools::tracked_paths::begin_run(&config.workspace_root);
    let _final_repair = provider_call::enter_final_repair(options.final_repair.as_ref());
    let mut plan = RequirementPlan::default();
    let run = (client, session, user_prompt, required_paths, config, ui);
    let stages =
        implementation_completion::structured_stage_completion::StageFunnel::enter(&options);
    let result = stages.finish(run_session_planned(run, options, &mut plan), config);
    plan.finish(result.is_ok(), ui.interrupted());
    result
}

type RunArgs<'a, 'c> = (
    &'a mut (dyn ChatClient + 'c),
    &'a mut SessionSnapshot,
    &'a str,
    &'a [String],
    &'a Config,
    &'a dyn InteractionUi,
);

fn run_session_planned(
    run: RunArgs<'_, '_>,
    options: RunSessionOptions,
    plan: &mut RequirementPlan,
) -> anyhow::Result<RunSessionOutcome> {
    let (client, session, user_prompt, required_paths, config, ui) = run;
    crate::planner::structured_stages::session_policy::resolve_from_env()?;
    // Install the run's exact-value secret scope. The CLI installs the same
    // scope during config resolution; direct minimal-loop callers get it here.
    // A source refusal is propagated so the run refuses honestly.
    crate::config::install_run_secret_scope(config)?;
    let keep_spill = std::env::var("COMMANDAGENT_KEEP_SPILL").is_ok_and(|v| v == "1");
    let spill = crate::tools::output_spill::SpillStore::open(&session.id, keep_spill, config);
    let (registry, _schema_tools, admission) =
        profile_tool_runtime::session_registry(config, &*client, &options)?;
    registry.set_spill_handle(spill.handle());
    let mut native_tools_enabled = super::tool_protocol::native_tools_enabled(
        config.tool_protocol,
        client.supports_native_tools(&config.model),
        session.native_tools_disabled,
    );
    let (completion_contract, combined_contract) =
        super::declared_verify::load_contract_views(config, &options)?;
    let mut obligation_review = CompletionObligationReview::start(
        config,
        options.scope == RunSessionScope::MinimalLoop,
        combined_contract.is_some(),
    )?;
    let mut budget_closing =
        super::budget_closing::BudgetClosing::start(config, &options, combined_contract.is_some())?;
    // Issue #1265: default-on, guidance-only, and completely silent whenever
    // the #957 closing notice is active.
    let mut low_budget_wrap_up = low_budget_wrap_up::LowBudgetWrapUp::start(
        config,
        &options,
        combined_contract.is_some(),
        budget_closing.is_enabled(),
        admission,
    )?;
    plan.start(
        config,
        &options,
        combined_contract.is_some(),
        &session.messages,
        &*client,
    )?;
    let implementation_completion =
        ImplementationCompletion::capture(config, &options, required_paths);
    let explicit_required_paths = !required_paths.is_empty();
    let path_sources = effective_required_path_sources(
        &config.workspace_root,
        required_paths,
        user_prompt,
        completion_contract
            .as_ref()
            .map(|contract| contract.required_paths.as_slice())
            .unwrap_or(&[]),
        &options,
    );
    let required_paths = path_sources.effective_required_paths.clone();
    let initially_missing_paths = missing_paths(&config.workspace_root, &required_paths);
    emit_step_obligation_scope(
        config.eval_events_path.as_deref(),
        &options,
        &path_sources,
        &initially_missing_paths,
    );
    let mut pending_feedback: Option<String> = None;
    let mut verify_attempts = 0usize;
    let mut last_blocking_reason: Option<String> = None;
    let last_provider_error: Option<String> = None;
    let mut write_or_edit_seen = false;
    let mut max_length_guard =
        max_length_guard::MaxLengthGuard::new(options.max_length_no_tool_call_limit);
    let mut empty_feedbacks = 0usize;
    let mut empty_fresh_retry_pending = false;
    let mut provider_turn_timeouts = 0usize;
    let mut changed_paths: Vec<String> = Vec::new();
    let mut tool_call_count = 0usize;
    let contract_runtime_enabled = options.contract_runtime_enabled();
    let artifact_recovery_enabled =
        explicit_required_paths || (contract_runtime_enabled && combined_contract.is_some());
    let mut artifact_non_edit_streak = 0usize;
    let mut artifact_recovery_state = ArtifactRecoveryState::default();
    let mut stage_boundary_tracker =
        implementation_completion::structured_stage_completion::stage_boundary_tracker();
    let mut verify_repair_state = VerifyRepairState::default();
    let mut write_required_state = WriteRequiredState::default();
    let mut recoverable_tool_error_state = RecoverableToolErrorState::default();
    // Issue #1238: a run-wide cap on dangerous-command refusals, never reset by
    // a success. Inside a planner plan run every step and repair shares one
    // counter through the run scope; elsewhere this session gets its own.
    let dangerous_command_run = dangerous_command_limit::current_handle();
    let mut execution_progress_tracker = ExecutionProgressTracker::default();
    let mut post_write_completion_tracker = PostWriteCompletionTracker::default();
    let mut post_edit_wrap_up = post_edit_wrap_up::PostEditWrapUp::default();
    let mut kev_gate =
        super::kev_client::KevGate::from_env(&session.id, user_prompt, &config.workspace_root);
    kev_gate.set_spill_handle(spill.handle());
    let mut guard = repeat_failure_guard::RepeatFailureGuard::start(config);
    let guard_on = repeat_failure_guard::enabled_from_env(kev_gate.is_enabled());
    let mut budget_observation = budget_exhaustion_observation::BudgetObservation::default();
    let mut workspace_progress =
        workspace_progress::WorkspaceProgress::start(&config.workspace_root);
    super::evidence::run_attribution::begin(config);
    let mut edit_anchor_recovery_state = EditAnchorRecoveryState::default();
    let mut route_unbound_recovery_state =
        super::route_unbound_recovery::RouteUnboundRecoveryState::default();
    let mut malformed_native_tool_feedbacks = 0usize;
    // Issue #1275: the actual-token-anchored compaction tracker for this session.
    let mut compaction_tracker = CompactionBudgetTracker::new(config.context_budget);
    let mut output_limit =
        output_limit_feedback::OutputLimitFeedback::new(config.eval_events_path.as_deref());
    let step_capability_gate = StepCapabilityGate::from_prompt(user_prompt, &options);
    let mut step_wall_clock =
        stage_wall_clock::StageWallClock::start(config, &options, Instant::now());
    let mut time_sinks: Vec<TimeSink> = Vec::new();
    let iteration_limit = if contract_runtime_enabled && combined_contract.is_some() {
        config.max_iterations
            + ARTIFACT_RECOVERY_ATTEMPT_LIMIT.saturating_mul(required_paths.len().max(1))
            + 1
    } else {
        config.max_iterations
    }
    .saturating_add(EMPTY_RESPONSE_RECOVERY_EXTRA_ITERATIONS);
    let escalation_carryover = options.escalation_carryover.as_ref();
    let initial_read_only_streak = stagnation_carryover::seed_from_options(
        &options,
        config.eval_events_path.as_deref(),
        config.max_iterations,
    );
    let mut pressure_inputs = PressureInputs {
        read_only_streak: initial_read_only_streak,
        remaining_budget: config.max_iterations,
        ..PressureInputs::default()
    };
    let mut pressure_state: PressureState;
    if let Some(outcome) = step_wall_clock.short_circuit_step(
        config,
        &options,
        user_prompt,
        &required_paths,
        completion_contract
            .as_ref()
            .filter(|_| contract_runtime_enabled),
        &mut verify_attempts,
        StepShortCircuitAt::Start,
        write_or_edit_seen,
        &implementation_completion,
        &changed_paths,
        &mut time_sinks,
    )? {
        return Ok(outcome);
    }
    session
        .messages
        .push(ConversationMessage::user(user_prompt.to_string()));
    let profile_guidance = resolve_profile_runtime(&config.profile).guidance(user_prompt);

    for iteration in 0..iteration_limit {
        step_wall_clock.stop_structured(config, &options, &time_sinks)?;
        let waiting = pending_feedback.is_some() || output_limit.sentence_waiting();
        let short_circuit = if iteration > 0 && !waiting {
            step_wall_clock.short_circuit_step(
                config,
                &options,
                user_prompt,
                &required_paths,
                completion_contract
                    .as_ref()
                    .filter(|_| contract_runtime_enabled),
                &mut verify_attempts,
                StepShortCircuitAt::Iteration,
                write_or_edit_seen,
                &implementation_completion,
                &changed_paths,
                &mut time_sinks,
            )?
        } else {
            None
        };
        if let Some(mut outcome) = short_circuit {
            outcome.iterations = iteration;
            outcome.tool_calls = tool_call_count;
            return Ok(outcome);
        }
        let iterations_used = iteration + 1;
        budget_observation.note_iteration(iterations_used);
        let remaining_iterations = iteration_limit.saturating_sub(iterations_used);
        pressure_inputs.remaining_budget = remaining_iterations;
        pressure_state = transition(pressure_inputs.clone());
        if options.scope == RunSessionScope::PlanRunStep
            && !implement_step(&options)
            && pressure_state.feedback_level == Some(PressureLevel::WriteRequired)
            && write_required_state.selected_targets().is_empty()
        {
            let anchor_failure = stagnation_carryover::strongest_anchor_failure(
                edit_anchor_recovery_state.strongest_failure(),
                escalation_carryover,
            );
            if let Some(feedback) =
                super::read_only_stagnation_feedback::maybe_read_only_stagnation_feedback(
                    config.eval_events_path.as_deref(),
                    &config.workspace_root,
                    &config.profile,
                    user_prompt,
                    pressure_state.read_only_streak(),
                    pressure_inputs.no_progress_streak,
                    &options,
                    &mut write_required_state,
                    &verify_repair_state.pending_error_context,
                    &verify_repair_state.changed_paths_at_failure,
                    &required_paths,
                    &changed_paths,
                    anchor_failure,
                )
            {
                last_blocking_reason = Some(READ_ONLY_STAGNATION_REASON.to_string());
                pending_feedback = Some(feedback);
            }
        }
        let now = Instant::now();
        step_wall_clock.stop_if_exhausted(now, config, &options, &time_sinks)?;
        if ui.interrupted() {
            bail!("interrupted by user");
        }
        if iteration == 0 && pending_feedback.is_none() {
            pending_feedback = repair_start_feedback::repair_start_write_guidance(
                config.eval_events_path.as_deref(),
                &options,
                initial_read_only_streak,
                config.max_iterations,
            );
        }
        let specs = registry.specs().to_vec();
        let request_tools = if native_tools_enabled {
            specs.clone()
        } else {
            Vec::new()
        };
        let empty_fresh_retry_active = empty_fresh_retry_pending;
        // Issue #1265: consume the step-1 queue on every iteration, so a nudge
        // from an earlier turn can never stay stale, and the low-budget notice
        // can defer one turn without being marked delivered.
        let step1_on_request = post_edit_wrap_up.take_queued_for_request()
            && !empty_fresh_retry_active
            && pending_feedback.is_some();
        let request_feedback = budget_closing.request_feedback(
            remaining_iterations,
            iteration_limit,
            pending_feedback
                .as_deref()
                .filter(|_| !empty_fresh_retry_active),
        );
        let request_feedback = low_budget_wrap_up.compose(
            remaining_iterations,
            iteration_limit,
            request_feedback,
            step1_on_request,
            || workspace_progress.low_budget_view(&config.workspace_root),
        );
        let request_feedback = output_limit.compose(request_feedback);
        if empty_fresh_retry_active {
            // A fresh retry sends a single user message, so its request is not the
            // session history; only the character rule applies, exactly as before.
            compact_and_record(&mut session.messages, config);
        } else {
            compact_session(
                &mut session.messages,
                &CompactionRequest {
                    config,
                    specs: &specs,
                    root: &config.workspace_root,
                    guidance: options.prompt_guidance(profile_guidance.as_deref()),
                    mode: if native_tools_enabled {
                        ToolPromptMode::Native
                    } else {
                        ToolPromptMode::XmlFallback
                    },
                    tools_tokens: estimate_tools_tokens(&specs, native_tools_enabled),
                    feedback: request_feedback.as_deref(),
                },
                &mut compaction_tracker,
            );
        }
        let request_estimate = compaction_tracker.request_estimate(
            &session.messages,
            estimate_tokens(request_feedback.as_deref().unwrap_or("")),
        );
        let fresh_retry_messages;
        let mut request_messages = if empty_fresh_retry_active {
            empty_fresh_retry_pending = false;
            eval_events::emit(
                config.eval_events_path.as_deref(),
                json!({
                    "event": "empty_response_escalation",
                    "stage": "fresh_session_retry",
                    "attempt": empty_feedbacks + 1,
                    "session_scope": options.scope.as_str(),
                    "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
                    "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
                }),
            );
            fresh_retry_messages = vec![ConversationMessage::user(user_prompt.to_string())];
            build_guided_request_messages(
                &fresh_retry_messages,
                &specs,
                &config.workspace_root,
                request_feedback.as_deref(),
                options.prompt_guidance(profile_guidance.as_deref()),
                if native_tools_enabled {
                    ToolPromptMode::Native
                } else {
                    ToolPromptMode::XmlFallback
                },
            )
        } else {
            build_guided_request_messages(
                &session.messages,
                &specs,
                &config.workspace_root,
                request_feedback.as_deref(),
                options.prompt_guidance(profile_guidance.as_deref()),
                if native_tools_enabled {
                    ToolPromptMode::Native
                } else {
                    ToolPromptMode::XmlFallback
                },
            )
        };
        plan.prepare_request(
            &mut request_messages,
            &session.messages,
            remaining_iterations,
        );
        budget_closing.note_request(&request_messages);
        low_budget_wrap_up.note_request(&request_messages);
        let label = format!("{} {}", client.label(), config.model);
        let call_scope = provider_call_scope_for_options(&options, pending_feedback.as_deref());
        let provider_stage = step_wall_clock.current_stage_id().map(str::to_string);
        let mut transient_retry = provider_transient_retry::ProviderTransientRetry::new();
        let (chat_outcome, mut turn_events) = loop {
            let turn_events = ExecutionTelemetry::new(config.eval_events_path.as_deref());
            let chat_outcome = {
                let mut guard = ui.before_model_call(&label);
                let (mut watch, shared) = output_limit.watch_shared(&mut *client);
                let request = provider_call::ProviderChatRequest {
                    scope: call_scope,
                    model: &config.model,
                    messages: &request_messages,
                    tools: &request_tools,
                    native_tools_enabled,
                };
                let mut outcome = if low_budget_wrap_up.enabled() {
                    low_budget_wrap_up.chat_with_cancel_and_stream(
                        &mut watch,
                        shared,
                        config,
                        request,
                        || ui.interrupted(),
                        &mut |chunk| guard.push_assistant_chunk(chunk),
                    )
                } else {
                    budget_closing.chat_with_cancel_and_stream(
                        &mut watch,
                        shared,
                        config,
                        request,
                        || ui.interrupted(),
                        &mut |chunk| guard.push_assistant_chunk(chunk),
                    )
                };
                if let Err(err) = guard.finish_assistant_stream()
                    && outcome.result.is_ok()
                {
                    outcome.result =
                        Err(anyhow::anyhow!("failed to finish provider stream: {err:#}"));
                }
                outcome
            };
            output_limit.settle();
            let attempt_sink = TimeSink {
                kind: "provider",
                label: call_scope.as_str().to_string(),
                duration_ms: chat_outcome.elapsed.as_millis(),
            };
            step_wall_clock.record_sink(provider_stage.as_deref(), attempt_sink.clone());
            record_time_sink(&mut time_sinks, attempt_sink);
            step_wall_clock.stop_structured(config, &options, &time_sinks)?;
            let retry_remaining = step_wall_clock.remaining(Instant::now());
            if !transient_retry.should_resend(&chat_outcome, config, retry_remaining, ui) {
                break (chat_outcome, turn_events);
            }
        };
        let provider_turn_elapsed = chat_outcome.elapsed;
        // Issue #1192: the stream deadlines (idle / total) are decided in the
        // stream_deadline leaf; the loop only wires the settlement in. With no
        // stream deadline in force `timeout_cap_secs` is the chat cap and
        // `fired` is absent, so the elapsed fallback, the timeout event, and the
        // stop reason are exactly as before.
        let settlement = chat_outcome.stream_settlement;
        let fired = settlement.fired;
        let provider_turn_timed_out =
            chat_outcome.turn_timed_out(settlement.timeout_cap_secs, provider_turn_elapsed);
        // Issue #1156: a streamed turn whose deadline came after the first chunk
        // is terminal (never resent), but still a timeout to report once.
        let streamed_timeout = chat_outcome.deadline_after_first_chunk;
        let chat_result = chat_outcome.result;
        if provider_turn_timed_out || streamed_timeout {
            provider_turn_timeouts += 1;
            let terminal = streamed_timeout || provider_turn_timeouts > 1;
            emit_provider_turn_timeout(config, &options, provider_turn_timeouts, terminal, fired);
            if terminal {
                return stop_for_provider_turn_timeout(
                    config,
                    user_prompt,
                    &options,
                    &changed_paths,
                    verify_attempts,
                    tool_call_count,
                    last_blocking_reason,
                    provider_turn_timeouts,
                    provider_turn_elapsed,
                    streamed_timeout,
                    fired,
                );
            }
            pending_feedback = Some(super::feedback::provider_turn_timeout(
                fired
                    .map(|fired| fired.secs)
                    .unwrap_or(config.chat_timeout_secs),
            ));
            continue;
        } else if provider_turn_timeouts > 0 {
            eval_events::emit(
                config.eval_events_path.as_deref(),
                json!({
                    "event": "provider_turn_timeout_recovered",
                    "after_timeouts": provider_turn_timeouts,
                    "session_scope": options.scope.as_str(),
                    "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
                    "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
                }),
            );
            provider_turn_timeouts = 0;
        }
        let carried_feedback = pending_feedback.clone();
        let mut reply = match chat_result {
            Ok(reply) => {
                pending_feedback = None;
                malformed_native_tool_feedbacks = 0;
                reply
            }
            Err(err)
                if native_tools_enabled
                    && provider_error_allows_native_tool_retry(&err)
                    && malformed_native_tool_feedbacks < MALFORMED_NATIVE_TOOL_RETRY_LIMIT =>
            {
                malformed_native_tool_feedbacks += 1;
                eval_events::emit(
                    config.eval_events_path.as_deref(),
                    json!({
                        "event": "native_tool_parse_retry_feedback",
                        "attempt": malformed_native_tool_feedbacks,
                        "attempt_limit": MALFORMED_NATIVE_TOOL_RETRY_LIMIT,
                        "reason": eval_events::body_snippet(&err.to_string()),
                    }),
                );
                pending_feedback = Some(super::feedback::malformed_tool_call(&err.to_string()));
                output_limit.observe_malformed(&err, config.num_predict);
                continue;
            }
            Err(err)
                if native_tools_enabled
                    && client.allows_xml_fallback()
                    && !profile_tool_runtime::blocks_xml_fallback()
                    && provider_error_allows_xml_fallback(&err) =>
            {
                eval_events::emit(
                    config.eval_events_path.as_deref(),
                    json!({
                        "event": "fallback_decision",
                        "from": "native_tools",
                        "to": "xml_fallback",
                        "allowed": true,
                        "reason": eval_events::body_snippet(&err.to_string()),
                    }),
                );
                native_tools_enabled = false;
                session.native_tools_disabled = true;
                pending_feedback = Some(super::feedback::malformed_tool_call(&err.to_string()));
                output_limit.observe_malformed(&err, config.num_predict);
                continue;
            }
            Err(err) => {
                let message = err.to_string();
                if native_tools_enabled && client.allows_xml_fallback() {
                    eval_events::emit(
                        config.eval_events_path.as_deref(),
                        json!({
                            "event": "fallback_decision",
                            "from": "native_tools",
                            "to": "xml_fallback",
                            "allowed": false,
                            "reason": eval_events::body_snippet(&message),
                        }),
                    );
                }
                return Err(err);
            }
        };
        if !empty_fresh_retry_active {
            // A fresh retry sends a single user message, so its reported usage
            // must not become the anchor for the full session history.
            compaction_tracker.observe_reply(reply.prompt_tokens, request_estimate);
        }
        let plan_only_turn = plan.capture_reply(&mut reply);
        if config.tool_protocol == Some(crate::config::ToolProtocol::Text) {
            match super::tool_protocol::normalize_text_reply(&mut reply, &specs) {
                Ok(repairs) => {
                    for repair in repairs {
                        super::tool_parse_repair::record_applied(
                            config,
                            options.phase_scope.as_deref(),
                            &repair,
                        )?;
                    }
                }
                Err(error) => {
                    super::tool_parse_failure::record_normalization_failure(
                        config,
                        options.phase_scope.as_deref(),
                        &reply.content,
                        &error,
                    );
                    return Err(error);
                }
            }
        }
        turn_events.response(&reply, config.num_predict, output_limit.provider_cut_off());
        if reply.tool_calls.is_empty() {
            turn_events.finish()?;
        }
        ui.publish_status(UiStatus::for_model_reply(
            config,
            &config.model,
            client.label(),
            reply.prompt_tokens,
            reply.completion_tokens,
        ));
        if ui.interrupted() {
            bail!("interrupted by user");
        }
        let cut_off = cut_off_reply::decide(
            &reply,
            output_limit.provider_cut_off(),
            config.num_predict,
            provider_turn_elapsed,
            &mut max_length_guard,
        );
        if cut_off == cut_off_reply::CutOffDecision::Stop {
            drop(turn_events);
            return Err(max_length_guard.stop(config, &options, user_prompt, &changed_paths));
        }
        output_limit.observe_reply(&reply, config.num_predict);
        if plan_only_turn {
            continue;
        }
        let mut tool_calls = Vec::new();
        for mut call in reply.tool_calls.clone() {
            let raw_shape = eval_events::argument_shape(&call.arguments);
            eval_events::emit(
                config.eval_events_path.as_deref(),
                json!({
                    "event": "tool_call_raw",
                    "name": call.name.as_str(),
                    "arguments": raw_shape,
                }),
            );
            let recovered =
                profile_tool_runtime::recover_tool_arguments(&call.name, call.arguments.clone());
            if recovered.changed {
                eval_events::emit(
                    config.eval_events_path.as_deref(),
                    json!({
                        "event": "tool_args_recovered",
                        "name": call.name.as_str(),
                        "changes": recovered.changes,
                        "arguments": eval_events::argument_shape(&recovered.arguments),
                    }),
                );
                call.arguments = recovered.arguments;
            }
            tool_calls.push(call);
        }
        tool_call_count += tool_calls.len();
        let empty_reply_without_tools = tool_calls.is_empty() && reply.content.trim().is_empty();
        let asked_again = cut_off == cut_off_reply::CutOffDecision::AskAgain;
        if !asked_again
            && !empty_reply_without_tools
            && (empty_feedbacks > 0 || empty_fresh_retry_active)
        {
            eval_events::emit(
                config.eval_events_path.as_deref(),
                json!({
                    "event": "empty_response_recovered",
                    "after_empty_responses": empty_feedbacks,
                    "fresh_session_retry": empty_fresh_retry_active,
                    "session_scope": options.scope.as_str(),
                    "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
                    "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
                }),
            );
            empty_feedbacks = 0;
            empty_fresh_retry_pending = false;
        }
        let mut message = ConversationMessage::assistant(reply.content.clone(), tool_calls.clone());
        message.reasoning = chat_outcome.reasoning.unwrap_or_default();
        session.messages.push(message);
        if tool_calls.is_empty() {
            let mut missing = missing_paths(&config.workspace_root, &required_paths);
            if asked_again {
                session.messages.pop();
                output_limit.note_missing_paths(&missing);
                pending_feedback = cut_off_reply::feedback_to_send_again(carried_feedback);
                last_blocking_reason = Some("reply cut off".to_string());
                continue;
            }
            if !missing.is_empty() {
                if remaining_iterations <= SETUP_SCAFFOLD_COMPLETION_REMAINING_THRESHOLD {
                    maybe_complete_setup_scaffold(
                        config,
                        &options,
                        user_prompt,
                        &missing,
                        SetupScaffoldCompletionTrigger::BudgetLow,
                        &mut changed_paths,
                    )?;
                    missing = missing_paths(&config.workspace_root, &required_paths);
                    if missing.is_empty() {
                        session.messages.pop();
                        step_wall_clock.stop_structured(config, &options, &time_sinks)?;
                        return Ok(stop_for_required_artifacts_satisfied(
                            config,
                            &required_paths,
                            RequiredArtifactsStop {
                                changed_paths,
                                iterations: iterations_used,
                                tool_calls: tool_call_count,
                                verify_attempts,
                                last_blocking_reason,
                                last_provider_error,
                            },
                        ));
                    }
                }
                session.messages.pop();
                artifact_non_edit_streak =
                    artifact_non_edit_streak.saturating_add(ARTIFACT_NON_EDIT_STAGNATION_THRESHOLD);
                artifact_recovery_state.record_action("no_tool_missing_artifacts");
                if maybe_rescue_artifact_recovery_exhaustion(
                    config,
                    &options,
                    user_prompt,
                    ArtifactRecoveryRescueInput {
                        state: &artifact_recovery_state,
                        non_edit_streak: artifact_non_edit_streak,
                        enabled: artifact_recovery_enabled,
                        missing_paths: &missing,
                    },
                    &mut changed_paths,
                )? {
                    missing = missing_paths(&config.workspace_root, &required_paths);
                    if missing.is_empty() {
                        step_wall_clock.stop_structured(config, &options, &time_sinks)?;
                        return Ok(stop_for_required_artifacts_satisfied(
                            config,
                            &required_paths,
                            RequiredArtifactsStop {
                                changed_paths,
                                iterations: iterations_used,
                                tool_calls: tool_call_count,
                                verify_attempts,
                                last_blocking_reason,
                                last_provider_error,
                            },
                        ));
                    }
                }
                if let Some(feedback) = maybe_artifact_recovery_feedback(
                    &mut artifact_recovery_state,
                    &mut artifact_non_edit_streak,
                    ArtifactRecoveryFeedbackContext {
                        eval_events_path: config.eval_events_path.as_deref(),
                        enabled: artifact_recovery_enabled,
                        missing_paths: &missing,
                        required_paths: &required_paths,
                        contract: completion_contract
                            .as_ref()
                            .filter(|_| contract_runtime_enabled),
                        root: &config.workspace_root,
                    },
                )? {
                    last_blocking_reason = Some("artifact creation stalled".to_string());
                    pending_feedback = Some(feedback);
                    continue;
                }
                last_blocking_reason =
                    Some(format!("missing required paths: {}", missing.join(", ")));
                pending_feedback = Some(super::feedback::missing_artifacts(&missing));
                continue;
            }
            if reply.content.trim().is_empty() {
                session.messages.pop();
                last_blocking_reason = Some("empty assistant response".to_string());
                if empty_fresh_retry_active {
                    return stop_for_model_empty_response(
                        config,
                        user_prompt,
                        &options,
                        &changed_paths,
                        verify_attempts,
                        tool_call_count,
                        last_blocking_reason,
                        last_provider_error,
                        empty_feedbacks + 1,
                    );
                }
                empty_feedbacks += 1;
                match empty_feedbacks {
                    1 => {
                        emit_empty_response_escalation(
                            config,
                            &options,
                            "nudge_1",
                            empty_feedbacks,
                        );
                        pending_feedback = Some(super::feedback::empty_response());
                        continue;
                    }
                    2 => {
                        emit_empty_response_escalation(
                            config,
                            &options,
                            "nudge_2",
                            empty_feedbacks,
                        );
                        pending_feedback =
                            Some(super::feedback::empty_response_reformulated(user_prompt));
                        continue;
                    }
                    3 => {
                        emit_empty_response_escalation(
                            config,
                            &options,
                            "fresh_session_retry_scheduled",
                            empty_feedbacks,
                        );
                        pending_feedback = None;
                        empty_fresh_retry_pending = true;
                        continue;
                    }
                    _ => {
                        return stop_for_model_empty_response(
                            config,
                            user_prompt,
                            &options,
                            &changed_paths,
                            verify_attempts,
                            tool_call_count,
                            last_blocking_reason,
                            last_provider_error,
                            empty_feedbacks,
                        );
                    }
                }
            }
            if let Some(feedback) =
                implementation_completion.feedback(config, &options, write_or_edit_seen)
            {
                session.messages.pop();
                last_blocking_reason =
                    Some(ImplementationCompletion::blocking_reason(&feedback).to_string());
                pending_feedback = Some(feedback);
                continue;
            }
            if options.requires_action_tool_feedback(write_or_edit_seen, tool_call_count)
                && (options.require_mutation_before_contract_short_circuit
                    || after_tool_completion::looks_like_action_prompt(&options, user_prompt))
                && !setup_step_policy::prompt_references_template_owned_artifacts(
                    &config.profile,
                    user_prompt,
                )
            {
                if pressure_state.no_progress_feedback_available(1) {
                    pressure_inputs.no_progress_streak =
                        pressure_inputs.no_progress_streak.saturating_add(1);
                    session.messages.pop();
                    last_blocking_reason = Some("completion without write".to_string());
                    pending_feedback = Some(super::feedback::completion_without_write());
                    continue;
                }
                session.messages.pop();
                let error = "missing tool call for action prompt after feedback";
                if config.tool_protocol == Some(crate::config::ToolProtocol::Text) {
                    super::tool_parse_failure::record_missing_call(
                        config,
                        options.phase_scope.as_deref(),
                        &reply.content,
                        error,
                    );
                }
                bail!(error);
            }
            if options.requires_action_tool_feedback(write_or_edit_seen, tool_call_count)
                && looks_like_progress_without_tool(&reply.content)
                && pressure_state.no_progress_feedback_available(NO_PROGRESS_FEEDBACK_LIMIT)
            {
                pressure_inputs.no_progress_streak =
                    pressure_inputs.no_progress_streak.saturating_add(1);
                session.messages.pop();
                last_blocking_reason = Some("progress text without tool call".to_string());
                let verify_commands =
                    setup_step_policy::verification_commands_from_prompt(user_prompt);
                let feedback = super::feedback::no_tool_progress(&verify_commands);
                eval_events::emit(
                    config.eval_events_path.as_deref(),
                    json!({
                        "event": "no_progress_feedback",
                        "attempt": pressure_inputs.no_progress_streak,
                        "verify_commands": verify_commands,
                        "feedback": eval_events::body_snippet(&feedback),
                    }),
                );
                pending_feedback = Some(feedback);
                continue;
            }
            let mut import_scan_paths = changed_paths.clone();
            import_scan_paths.extend(required_paths.iter().cloned());
            let missing_imports =
                scan_relative_imports(&config.workspace_root, &import_scan_paths)?;
            if !missing_imports.is_empty() {
                session.messages.pop();
                last_blocking_reason = Some("missing relative imports".to_string());
                pending_feedback = Some(format_missing_import_feedback(&missing_imports));
                continue;
            }
            if let Some(contract) = combined_contract
                .as_ref()
                .filter(|_| contract_runtime_enabled)
                .filter(|contract| contract.has_verify())
            {
                match handle_verify_repair_no_edit(
                    &config.workspace_root,
                    config.eval_events_path.as_deref(),
                    contract,
                    user_prompt,
                    &mut verify_repair_state,
                    &changed_paths,
                    &options,
                )? {
                    VerifyRepairNoEditOutcome::NoPendingFailure => {}
                    VerifyRepairNoEditOutcome::Feedback(feedback) => {
                        session.messages.pop();
                        last_blocking_reason = Some("verify repair missing edit".to_string());
                        pending_feedback = Some(feedback);
                        continue;
                    }
                    VerifyRepairNoEditOutcome::ObservationIncomplete(observation) => {
                        step_wall_clock.stop_structured(config, &options, &time_sinks)?;
                        return Ok(RunSessionOutcome {
                            final_text: reply.content,
                            stop_reason: RunStopReason::CompletionContractObservedIncomplete,
                            changed_paths,
                            iterations: iteration + 1,
                            tool_calls: tool_call_count,
                            missing_required_paths: observation.missing_paths,
                            missing_capabilities: observation.missing_capabilities,
                            missing_evidence: observation.missing_evidence,
                            missing_obligations: observation.missing_obligations,
                            verify_attempts,
                            last_blocking_reason,
                            last_provider_error,
                        });
                    }
                }
                step_wall_clock.stop_structured(config, &options, &time_sinks)?;
                let verify_started = Instant::now();
                let contract_outcome = step_wall_clock.run_verification(
                    verify_started,
                    config,
                    &options,
                    &mut time_sinks,
                    |pre_terminal| {
                        stage_wall_clock::verify_completion_contract_with_enforcement(
                            &config.workspace_root,
                            config.eval_events_path.as_deref(),
                            contract,
                            user_prompt,
                            &mut verify_attempts,
                            verify_repair_state.pending_signature.as_ref(),
                            verify_repair_state.pending_target,
                            &verify_repair_state.changed_paths_at_failure,
                            &changed_paths,
                            &[],
                            true,
                            options.dependency_setup_authority,
                            config.offline,
                            &config.profile,
                            &options,
                            super::declared_verify::visible_commands(config, &options),
                            pre_terminal,
                        )
                    },
                )?;
                match map_contract_outcome(
                    ContractSite::AssistantFinal {
                        reply_text: reply.content,
                    },
                    contract_outcome,
                    &required_paths,
                    verify_attempts,
                ) {
                    ContractTransition::Stop(stop) => {
                        stop.emit(config.eval_events_path.as_deref());
                        return Ok(stop.into_outcome(
                            changed_paths,
                            iteration + 1,
                            tool_call_count,
                            verify_attempts,
                            last_blocking_reason,
                            last_provider_error,
                        ));
                    }
                    ContractTransition::Repair(repair) => {
                        if repair.pop_reply {
                            session.messages.pop();
                        }
                        last_blocking_reason = Some("completion verify failed".to_string());
                        let feedback = repair.apply(&mut verify_repair_state, &changed_paths);
                        pending_feedback = Some(
                            super::route_unbound_recovery::feedback_or_route_unbound_recovery(
                                &mut route_unbound_recovery_state,
                                &mut write_required_state,
                                &config.workspace_root,
                                config.eval_events_path.as_deref(),
                                &contract.runtime_acceptance_report_for_run(
                                    &config.workspace_root,
                                    &config.profile,
                                ),
                                feedback,
                            ),
                        );
                        continue;
                    }
                }
            }
            if let Some(review) = obligation_review.after_normal_final(
                iterations_used,
                remaining_iterations,
                client,
                config,
                ui,
                user_prompt,
                &changed_paths,
            )? {
                session.messages.pop();
                pending_feedback = Some(review);
                continue;
            }
            if let Some(feedback) =
                budget_closing.before_normal_final(iterations_used, remaining_iterations)
            {
                session.messages.pop();
                last_blocking_reason =
                    Some(super::budget_closing::DEFERRAL_BLOCKING_REASON.to_string());
                pending_feedback = Some(feedback.to_string());
                continue;
            }
            step_wall_clock.stop_structured(config, &options, &time_sinks)?;
            return Ok(RunSessionOutcome {
                final_text: reply.content,
                stop_reason: RunStopReason::AssistantFinal,
                changed_paths,
                iterations: iteration + 1,
                tool_calls: tool_call_count,
                missing_required_paths: Vec::new(),
                missing_capabilities: Vec::new(),
                missing_evidence: Vec::new(),
                missing_obligations: Vec::new(),
                verify_attempts,
                last_blocking_reason,
                last_provider_error,
            });
        }

        let context = ToolContext {
            root: config.workspace_root.clone(),
            mode: ExecutionMode::Act,
            auto_approve: config.yes,
            interactive_approval: false,
            offline: config.offline,
            workspace_policy: crate::tools::workspace_policy::WorkspacePolicy::for_task_request(),
            eval_events_path: config.eval_events_path.clone(),
            expected_paths: tool_context_expected_paths(&required_paths, &options),
            protected_paths: super::protected_paths::from_contract(completion_contract.as_ref()),
        };
        let mut names_seen = BTreeSet::new();
        let mut batch_had_edit = false;
        let mut batch_changed_paths = Vec::new();
        let mut batch_non_edit_tools = 0usize;
        let mut batch_all_read_only_tools = !tool_calls.is_empty();
        let mut batch_read_turn = post_write_completion::ReadSeriesTurn::new();
        let mut batch_had_recoverable_tool_error = false;
        let mut batch_had_hidden_path_feedback = false;
        let mut batch_had_execution_progress = false;
        let mut batch_had_unread_stage_answer = false;
        let mut write_required_rejection: Option<(String, bool, usize, Vec<String>, String)> = None;
        let missing_before_batch = missing_paths(&config.workspace_root, &required_paths);
        let repair_batch_probe = repair_turn_observation::RepairBatchProbe::before_batch(
            &config.workspace_root,
            &options,
            &verify_repair_state.changed_paths_at_failure,
            &tool_calls,
        );
        for (call_index, mut call) in tool_calls.into_iter().enumerate() {
            let mut split_bash_segments = Vec::new();
            let mut bash_access = None;
            let mut bash_policy_substituted = false;
            if ui.interrupted() {
                bail!("interrupted by user");
            }
            batch_read_turn.note_call(
                &config.workspace_root,
                &call.name,
                registry.is_stage_tool(&call.name),
                &call.arguments,
            );
            let bash_command = recovered_bash_command(&call.name, &call.arguments);
            if let Some(reason) = crate::planner::recovery_inspection::tool_rejection(
                config,
                options.phase_scope.as_deref(),
                &call,
            )
            .or_else(|| {
                inspect_tool_policy::mutation_rejection(
                    options.step_kind,
                    &call.name,
                    bash_command.as_deref(),
                )
                .map(str::to_string)
            }) {
                batch_had_recoverable_tool_error = true;
                post_write_completion_tracker.note_recoverable_tool_error(&call.name);
                budget_observation.note_tool_error(&call.name);
                last_blocking_reason = Some("inspect_mutation_rejected".to_string());
                let error = anyhow::anyhow!("{reason}");
                let repeats = recoverable_tool_error_state.record(&call.name, &error);
                eval_events::emit(
                    config.eval_events_path.as_deref(),
                    json!({
                        "event": "inspect_mutation_tool_rejected",
                        "name": call.name.as_str(),
                        "step_kind": "inspect",
                        "reason": reason,
                        "repeat_count": repeats,
                    }),
                );
                if repeats >= recoverable_tool_error_repeat_limit() {
                    bail!("inspect mutation tool request repeated: {reason}");
                }
                crate::tools::profile_tools::schema::invocation::discard_receipt(&call.name);
                session.messages.push(ConversationMessage::tool_result(
                    call.name,
                    Some(call.id),
                    format!("Tool rejected: {reason}. Continue with read-only inspection tools."),
                ));
                continue;
            }
            if let Some(rejection) = write_required_state.reject_if_read_only_or_wrong_target(
                &config.workspace_root,
                config.eval_events_path.as_deref(),
                &call,
                ReadOnlyToolRejectionContext {
                    read_only_streak: pressure_state.read_only_streak(),
                    session_scope: options.scope.as_str(),
                    step_kind: options
                        .step_kind
                        .map(RunSessionStepKind::as_str)
                        .unwrap_or(""),
                    phase_scope: options.phase_scope.as_deref(),
                },
            ) {
                batch_had_recoverable_tool_error = true;
                post_write_completion_tracker.note_recoverable_tool_error(&call.name);
                budget_observation.note_tool_error(&call.name);
                budget_closing.note_write_failure(&call.name, &call.arguments);
                last_blocking_reason = Some(READ_ONLY_STAGNATION_REASON.to_string());
                let feedback = rejection.feedback.clone();
                let selected_targets = write_required_state.selected_targets().to_vec();
                let selection_reason = write_required_state
                    .selection_reason()
                    .map(|reason| reason.as_str().to_string())
                    .unwrap_or_default();
                crate::tools::profile_tools::schema::invocation::discard_receipt(&call.name);
                session.messages.push(ConversationMessage::tool_result(
                    call.name,
                    Some(call.id),
                    feedback.clone(),
                ));
                write_required_rejection = Some((
                    feedback,
                    rejection.exhausted,
                    rejection.no_write_attempts,
                    selected_targets,
                    selection_reason,
                ));
                break;
            }
            let write_required_off_target_warning = write_required_state.off_target_write_warning(
                &config.workspace_root,
                config.eval_events_path.as_deref(),
                &call,
                ReadOnlyToolRejectionContext {
                    read_only_streak: pressure_state.read_only_streak(),
                    session_scope: options.scope.as_str(),
                    step_kind: options
                        .step_kind
                        .map(RunSessionStepKind::as_str)
                        .unwrap_or(""),
                    phase_scope: options.phase_scope.as_deref(),
                },
            );
            let call_is_edit = matches!(call.name.as_str(), "Write" | "Edit");
            if !matches!(call.name.as_str(), "Read" | "Glob" | "Grep")
                && !registry.is_stage_tool(&call.name)
            {
                batch_all_read_only_tools = false;
            }
            if call_is_edit {
                batch_had_edit = true;
            } else {
                batch_non_edit_tools += 1;
            }
            let _ = names_seen.insert(call.name.clone());
            if !crate::tools::hidden_path::tool_arguments_reference_hidden(
                &call.name,
                &call.arguments,
                &config.workspace_root,
            ) && let (Some(command), Some(decision)) = (
                recovered_bash_command(&call.name, &call.arguments),
                runtime_bash_policy_decision(
                    &options,
                    &call.name,
                    &call.arguments,
                    &config.workspace_root,
                    &spill,
                ),
            ) {
                runtime_bash_policy_telemetry::emit_policy(
                    config.eval_events_path.as_deref(),
                    &decision,
                    &command,
                );
                if decision.blocked && decision.policy_error_kind == "dangerous_command" {
                    // Issue #1238: a Verify or Report step's dangerous command is
                    // refused before it runs and counts against the same per-run
                    // cap as the tool's own refusal. The leaf owns every effect.
                    batch_had_recoverable_tool_error = true;
                    let targets = dangerous_command_limit::RefusalTargets::new(
                        &mut post_write_completion_tracker,
                        &mut budget_closing,
                        session,
                        Some(call.id.clone()),
                    );
                    dangerous_command_limit::record_prejudged_refusal(
                        &dangerous_command_run,
                        &mut recoverable_tool_error_state,
                        &call.name,
                        recoverable_tool_error_repeat_limit(),
                        config.eval_events_path.as_deref(),
                        targets,
                        decision.structural_dangerous.unwrap_or_default(),
                    )?;
                    continue;
                }
                if decision.blocked {
                    batch_had_recoverable_tool_error = true;
                    post_write_completion_tracker.note_recoverable_tool_error(&call.name);
                    budget_closing.note_bash_rejected(&call.name);
                    let policy_error =
                        anyhow::anyhow!("{}: {}", decision.policy_error_kind, decision.reason);
                    let repeats = recoverable_tool_error_state.record(&call.name, &policy_error);
                    eval_events::emit(
                        config.eval_events_path.as_deref(),
                        json!({
                            "event": "tool_policy_error",
                            "name": call.name.as_str(),
                            "policy_error_kind": decision.policy_error_kind,
                            "verify_command_violation_kind": decision.violation_kind,
                            "bash_policy_purpose": decision.bash_policy_purpose,
                            "step_kind": decision.step_kind,
                            "deterministic_verifier_evidence": false,
                            "repeat_count": repeats,
                        }),
                    );
                    // Issue #1236: substitute on the last chance before the stop.
                    // With the default limit of 3 this is the second refusal, as
                    // before; a limit of 1 stops with no substitution at all.
                    let repeat_limit = recoverable_tool_error_repeat_limit();
                    if decision.policy_error_kind == "verify_command_policy_error"
                        && repeat_limit > 1
                        && repeats >= repeat_limit - 1
                        && let Some(substitute) =
                            deterministic_verify_substitute(&config.workspace_root, &required_paths)
                    {
                        eval_events::emit(
                            config.eval_events_path.as_deref(),
                            json!({
                                "event": "verify_command_substituted",
                                "original": eval_events::body_snippet(&command),
                                "substitute": &substitute,
                                "reason": "policy_repetition",
                                "repeat_count": repeats,
                                "step_kind": decision.step_kind,
                                "oracle_tier": "degraded",
                                "degradation": "deterministic_expected_path_substitution",
                            }),
                        );
                        eval_events::emit(
                            config.eval_events_path.as_deref(),
                            json!({
                                "event": "step_oracle_tier_degraded",
                                "reason": "policy_repetition",
                                "oracle_tier": "degraded",
                                "original": eval_events::body_snippet(&command),
                                "substitute": &substitute,
                                "step_kind": decision.step_kind,
                            }),
                        );
                        set_bash_command(&mut call.arguments, substitute);
                        bash_policy_substituted = true;
                        recoverable_tool_error_state.reset();
                    } else {
                        eval_events::emit(
                            config.eval_events_path.as_deref(),
                            json!({
                                "event": "tool_validation_error",
                                "name": call.name.as_str(),
                                "error_kind": decision.policy_error_kind,
                                "missing_arg": null,
                                "repeat_count": repeats,
                            }),
                        );
                        if repeats >= repeat_limit {
                            eval_events::emit(
                                config.eval_events_path.as_deref(),
                                json!({
                                    "event": "loop_stop",
                                    "reason": "recoverable_tool_error_repeated",
                                    "name": call.name.as_str(),
                                    "error_kind": decision.policy_error_kind,
                                    "repeat_count": repeats - 1,
                                }),
                            );
                            bail!(
                                "recoverable tool error repeated: {}",
                                decision.policy_error_kind
                            );
                        }
                        let mut feedback =
                            super::verify_refusal_hint::recoverable_tool_feedback_for_repeat(
                                &call.name,
                                &policy_error,
                                &command,
                                &config.workspace_root,
                                repeats,
                                config.eval_events_path.as_deref(),
                            );
                        let access = decision.bash_access.as_ref();
                        if let Some(notice) = notice_for(&policy_error.to_string(), access, false) {
                            feedback.push_str(&format!("\n{notice}"));
                        }
                        session.messages.push(ConversationMessage::tool_result(
                            call.name,
                            Some(call.id),
                            feedback,
                        ));
                        continue;
                    }
                }
                if let Some(normalized_command) = decision.normalized_command.clone() {
                    runtime_bash_policy_telemetry::emit_normalization(
                        config.eval_events_path.as_deref(),
                        &decision,
                        &command,
                        &normalized_command,
                    );
                    set_bash_command(&mut call.arguments, normalized_command);
                }
                split_bash_segments = decision.split_segments.clone();
                bash_access = decision.bash_access;
            }
            let events = config.eval_events_path.as_deref();
            let blocked = guard.before(guard_on, &call, bash_policy_substituted, iteration);
            if let Some(repeat_failure_guard::BlockedRepeat { message, class }) = blocked {
                repeat_failure_guard::push_blocked(session, &call, message);
                batch_had_recoverable_tool_error = true;
                post_write_completion_tracker.note_recoverable_tool_error(&call.name);
                budget_closing.note_bash_rejected(&call.name);
                post_edit_wrap_up.observe_blocked_repeat(class, events, &mut pending_feedback);
                continue;
            }
            let kev_soft_nudge = match kev_gate.before_tool_call(
                &call.name,
                &call.arguments,
                &config.workspace_root,
                config.eval_events_path.as_deref(),
            ) {
                super::kev_client::KevGuardDecision::Allow => None,
                super::kev_client::KevGuardDecision::SoftNudge(notice) => Some(notice),
                super::kev_client::KevGuardDecision::HardBlock(block_msg) => {
                    batch_had_recoverable_tool_error = true;
                    post_write_completion_tracker.note_recoverable_tool_error(&call.name);
                    budget_closing.note_bash_rejected(&call.name);
                    session.messages.push(ConversationMessage::tool_result(
                        call.name,
                        Some(call.id),
                        block_msg,
                    ));
                    continue;
                }
            };
            let tool_started = Instant::now();
            let result = {
                let _guard = ui.before_tool_call(&call.name);
                let split_has_install = split_bash_segments
                    .iter()
                    .any(|segment| segment.command.install_family().is_some());
                if call.name == "Bash"
                    && registry.allows(&call.name)
                    && (split_bash_segments.len() > 1 || split_has_install)
                {
                    crate::tools::allow_policy::authorize_current(
                        &call.name,
                        &call.arguments,
                        &context.root,
                        context.auto_approve,
                        context.interactive_approval,
                    )
                    .and_then(|()| {
                        execute_split_runtime_bash(
                            &split_bash_segments,
                            &context.root,
                            &config.profile,
                            options.dependency_setup_authority,
                            context.offline,
                            config.eval_events_path.as_deref(),
                            step_wall_clock.remaining(Instant::now()),
                            || ui.interrupted(),
                            || ui.force_interrupted(),
                        )
                    })
                } else {
                    let registry = registry
                        .for_call(config, chat_outcome.response, call_index)
                        .with_bash_access(bash_access.as_ref())
                        .with_step_remaining(step_wall_clock.remaining(Instant::now()));
                    registry.execute_with_cancel(
                        &call.name,
                        &call.arguments,
                        &context,
                        || ui.interrupted(),
                        || ui.force_interrupted(),
                    )
                }
            };
            let tool_stage = step_wall_clock.current_stage_id().map(str::to_string);
            let sink = TimeSink {
                kind: "tool",
                label: call.name.clone(),
                duration_ms: tool_started.elapsed().as_millis(),
            };
            step_wall_clock.record_sink(tool_stage.as_deref(), sink.clone());
            if step_wall_clock.has_stages() {
                record_time_sink(&mut time_sinks, sink);
            }
            let mut typed_refusal: Option<crate::state::RefusalDiagnostic> = None;
            let result = match result {
                Ok(result) => {
                    recoverable_tool_error_state.reset();
                    dangerous_command_run.note_successful_tool_call();
                    recoverable_tool_error_state.note_container_success(
                        &config.workspace_root,
                        &call.name,
                        &call.arguments,
                    );
                    eval_events::emit(
                        config.eval_events_path.as_deref(),
                        json!({
                            "event": "tool_execute",
                            "name": call.name.as_str(),
                            "status": "ok",
                        }),
                    );
                    let stage_notes = registry.take_stage_notes();
                    step_wall_clock.observe_stage_notes(&stage_notes, Instant::now());
                    if stage_notes.iter().any(|note| !note.progress) {
                        batch_had_unread_stage_answer = true;
                    }
                    if implementation_completion.absorb_stage_notes(stage_notes) {
                        batch_all_read_only_tools = false;
                        batch_had_execution_progress = true;
                    }
                    for path in registry.take_committed_paths() {
                        write_or_edit_seen = true;
                        guard.reset();
                        workspace_progress.note_successful_write();
                        super::evidence::run_attribution::record_write(config, &path);
                        post_write_completion_tracker.note_successful_write(&path);
                        kev_gate.note_successful_edit(
                            std::slice::from_ref(&path),
                            &config.workspace_root,
                        );
                        if !changed_paths.contains(&path) {
                            changed_paths.push(path.clone());
                        }
                        if !batch_changed_paths.contains(&path) {
                            batch_changed_paths.push(path);
                        }
                    }
                    batch_read_turn.note_read_success();
                    if matches!(call.name.as_str(), "Write" | "Edit") {
                        write_or_edit_seen = true;
                        workspace_progress.note_successful_write();
                        budget_observation.note_successful_write();
                        // Issue #1242: a new edit starts a fresh post-edit Bash
                        // failure count, so the wrap-up nudge can be given again.
                        post_edit_wrap_up.note_successful_write();
                        guard.reset();
                        kev_gate.note_successful_edit(&changed_paths, &config.workspace_root);
                        obligation_review.note_successful_edit();
                        budget_closing.note_write_success(&call.name, &call.arguments);
                        max_length_guard.write_or_edit_succeeded();
                        turn_events.write_or_edit_succeeded();
                        pressure_inputs.read_only_streak = 0;
                        pressure_inputs.no_progress_streak = 0;
                        pressure_inputs.anchor_failures = 0;
                        pressure_inputs.anchor_target = None;
                        pressure_state = transition(pressure_inputs.clone());
                        stagnation_carryover::record_streak(
                            escalation_carryover,
                            pressure_state.read_only_streak(),
                        );
                        edit_anchor_recovery_state
                            .note_successful_write(&config.workspace_root, &call.arguments);
                        let write_required_target_written = write_required_state
                            .note_successful_write(&config.workspace_root, &call.arguments);
                        if write_required_target_written {
                            pending_feedback = None;
                        }
                        if let Some(path) =
                            changed_path_from_call(&config.workspace_root, &call.arguments)
                        {
                            super::evidence::run_attribution::record_write(config, &path);
                            post_write_completion_tracker.note_successful_write(&path);
                            stagnation_carryover::record_successful_write_path(
                                escalation_carryover,
                                &path,
                            );
                            if !changed_paths.contains(&path) {
                                changed_paths.push(path.clone());
                            }
                            if !batch_changed_paths.contains(&path) {
                                batch_changed_paths.push(path);
                            }
                        }
                    }
                    result
                }
                Err(err) if dangerous_command_limit::is_dangerous_block(&call.name, &err) => {
                    batch_had_recoverable_tool_error = true;
                    post_write_completion_tracker.note_recoverable_tool_error(&call.name);
                    budget_observation.note_tool_error(&call.name);
                    budget_closing.note_tool_error(&call.name, &call.arguments, &err);
                    let stop = dangerous_command_limit::record_refusal(
                        &dangerous_command_run,
                        &mut recoverable_tool_error_state,
                        &call.name,
                        &err,
                        recoverable_tool_error_repeat_limit(),
                        config.eval_events_path.as_deref(),
                    );
                    if stop {
                        return Err(dangerous_command_limit::run_stop(&err));
                    }
                    dangerous_command_limit::refusal_feedback(&call.name, &err)
                }
                Err(err) if offline_command_refusal::is_offline_command_block(&call.name, &err) => {
                    batch_had_recoverable_tool_error = true;
                    post_write_completion_tracker.note_recoverable_tool_error(&call.name);
                    budget_observation.note_tool_error(&call.name);
                    budget_closing.note_tool_error(&call.name, &call.arguments, &err);
                    offline_command_refusal::record_refusal(
                        &mut recoverable_tool_error_state,
                        &call.name,
                        config.eval_events_path.as_deref(),
                    );
                    offline_command_refusal::refusal_feedback(&call.name)
                }
                Err(err) if recoverable_tool_error(&err) || recoverable_workspace_escape(&err) => {
                    typed_refusal = err
                        .downcast_ref::<crate::tools::profile_tools::ToolRefusalError>()
                        .and_then(|refusal| refusal.diagnostic.clone());
                    batch_had_recoverable_tool_error = true;
                    post_write_completion_tracker.note_recoverable_tool_error(&call.name);
                    budget_observation.note_tool_error(&call.name);
                    budget_closing.note_tool_error(&call.name, &call.arguments, &err);
                    let kind = tool_error_kind(&err);
                    let err_text = err.to_string();
                    let repeats = recoverable_tool_error_state.record(&call.name, &err);
                    let hidden_path_feedback = super::hidden_path_feedback::emit_for_error(
                        config.eval_events_path.as_deref(),
                        &config.profile,
                        &call.name,
                        &err,
                        repeats,
                    );
                    batch_had_hidden_path_feedback |= hidden_path_feedback.is_some();
                    let duration_ms = if kind == "command_timeout" {
                        extract_elapsed_ms(&err_text)
                    } else {
                        None
                    };
                    if let Some(duration_ms) = duration_ms {
                        let sink = TimeSink {
                            kind: "command",
                            label: extract_command_timeout_command(&err_text)
                                .unwrap_or_else(|| call.name.clone()),
                            duration_ms: u128::from(duration_ms),
                        };
                        step_wall_clock.record_sink(tool_stage.as_deref(), sink.clone());
                        record_time_sink(&mut time_sinks, sink);
                    }
                    eval_events::emit(
                        config.eval_events_path.as_deref(),
                        json!({
                            "event": "tool_validation_error",
                            "name": call.name.as_str(),
                            "error_kind": kind,
                            "missing_arg": missing_arg_name(&err),
                            "repeat_count": repeats,
                            "duration_ms": duration_ms,
                        }),
                    );
                    let edit_anchor_recovery = if kind == "edit_anchor_not_found" {
                        let recovery = edit_anchor_recovery_state
                            .record_failure(&config.workspace_root, &call.arguments);
                        if let Some(recovery) = &recovery {
                            emit_recovery_event(config.eval_events_path.as_deref(), recovery);
                            stagnation_carryover::record_anchor_recovery(
                                escalation_carryover,
                                recovery,
                            );
                        }
                        recovery
                    } else {
                        None
                    };
                    if kind == "command_timeout" {
                        let sink = command_timeout_sink_label(&err_text);
                        eval_events::emit(
                            config.eval_events_path.as_deref(),
                            json!({
                                "event": "command_timeout_repetition",
                                "name": call.name.as_str(),
                                "repeat_count": repeats,
                                "similarity_key": command_timeout_similarity_key(&err_text),
                                "sink": sink,
                                "duration_ms": duration_ms,
                                "strategy_feedback": repeats == COMMAND_TIMEOUT_STRATEGY_FEEDBACK_AT,
                                "terminal": repeats >= COMMAND_TIMEOUT_LOOP_LIMIT,
                            }),
                        );
                        if repeats >= COMMAND_TIMEOUT_LOOP_LIMIT {
                            eval_events::emit(
                                config.eval_events_path.as_deref(),
                                json!({
                                    "event": "loop_stop",
                                    "reason": "command_timeout_loop",
                                    "name": call.name.as_str(),
                                    "error_kind": kind,
                                    "repeat_count": repeats,
                                    "sink": sink,
                                    "top_time_sinks": time_sinks,
                                }),
                            );
                            bail!("command_timeout_loop: {sink}");
                        }
                        if repeats == COMMAND_TIMEOUT_STRATEGY_FEEDBACK_AT {
                            spill.clear_history_delivery();
                            continue_with_timeout_feedback(
                                session,
                                call,
                                command_timeout_strategy_feedback(&err_text, repeats),
                            );
                            continue;
                        }
                    }
                    // `N` counts occurrences, so the step stops when the same error
                    // is reached on its Nth occurrence. The edit-anchor path keeps
                    // its own hand-off threshold, one occurrence later.
                    let repeat_limit = recoverable_tool_error_repeat_limit();
                    let stop_repeats = if edit_anchor_recovery.is_some() {
                        repeat_limit.max(EDIT_ANCHOR_FULL_FILE_WRITE_THRESHOLD + 1)
                    } else {
                        repeat_limit
                    };
                    // Issue #1236: an escape refusal is bounded by *either* the
                    // identical-message streak or the run total, so neither a verbatim
                    // replay nor a renamed path can extend the run's allowance. The
                    // refusal itself still happened and nothing was written.
                    let workspace_escape = recoverable_workspace_escape(&err);
                    let stop_reached = repeats >= stop_repeats
                        || (workspace_escape
                            && recoverable_tool_error_state
                                .workspace_path_rejection_limit_reached());
                    if stop_reached {
                        // The event keeps its existing shape: the reason and fields
                        // are unchanged, so no recorded fixture moves.
                        eval_events::emit(
                            config.eval_events_path.as_deref(),
                            json!({
                                "event": "loop_stop",
                                "reason": "recoverable_tool_error_repeated",
                                "name": call.name.as_str(),
                                "error_kind": kind,
                                "repeat_count": repeats - 1,
                            }),
                        );
                        bail!("recoverable tool error repeated: {kind}");
                    }
                    hidden_path_feedback.unwrap_or_else(|| {
                        super::tool_feedback::recoverable_tool_feedback(
                            &call.name,
                            &err,
                            edit_anchor_recovery.as_ref(),
                        )
                    })
                }
                Err(err) => {
                    eval_events::emit(
                        config.eval_events_path.as_deref(),
                        json!({
                            "event": "tool_execute",
                            "name": call.name.as_str(),
                            "status": "error",
                            "error_kind": tool_error_kind(&err),
                        }),
                    );
                    return Err(err);
                }
            };
            if call.name == "Bash"
                && let Some(duration_ms) = extract_elapsed_ms(&result)
            {
                let sink = TimeSink {
                    kind: "command",
                    label: recovered_bash_command(&call.name, &call.arguments)
                        .unwrap_or_else(|| "Bash".to_string()),
                    duration_ms: u128::from(duration_ms),
                };
                step_wall_clock.record_sink(tool_stage.as_deref(), sink.clone());
                record_time_sink(&mut time_sinks, sink);
            }
            let execution_progress = (call.name == "Bash" && !bash_policy_substituted).then(|| {
                execution_progress_tracker.observe_bash(
                    recovered_bash_command(&call.name, &call.arguments).as_deref(),
                    &result,
                )
            });
            if let Some(execution_progress) = execution_progress {
                budget_observation.note_bash(execution_progress);
                max_length_guard.bash_finished(execution_progress, &call.name, &call.arguments);
                budget_closing.note_bash(
                    recovered_bash_command(&call.name, &call.arguments).as_deref(),
                    execution_progress,
                );
                obligation_review
                    .note_bash_result(execution_progress != ExecutionProgress::NotSuccessful);
                post_write_completion_tracker.note_bash_result(
                    execution_progress != ExecutionProgress::NotSuccessful,
                    crate::tools::bash::formatted_environment_failure_kind(&result),
                );
                // Issue #1242: after five failed Bash calls since the last edit,
                // hand the model one wrap-up nudge. It follows any feedback this
                // same batch already queued; it never stops the run and never
                // relaxes a gate.
                if let Some(guidance) = post_edit_wrap_up.observe_executed_bash(
                    &result,
                    execution_progress != ExecutionProgress::NotSuccessful,
                    config.eval_events_path.as_deref(),
                ) {
                    let guidance = post_edit_wrap_up::guidance_message(guidance);
                    pending_feedback = Some(match pending_feedback.take() {
                        Some(existing) => format!("{existing}\n\n{guidance}"),
                        None => guidance,
                    });
                }
            }
            if execution_progress == Some(ExecutionProgress::New) {
                batch_had_execution_progress = true;
                pressure_inputs.read_only_streak = 0;
                pressure_inputs.no_progress_streak = 0;
                pressure_inputs.anchor_failures = 0;
                pressure_inputs.anchor_target = None;
                pressure_state = transition(pressure_inputs.clone());
                stagnation_carryover::record_streak(
                    escalation_carryover,
                    pressure_state.read_only_streak(),
                );
            }
            let split = split_bash_segments.len() > 1;
            let notice = notice_for(&result, bash_access.as_ref(), split);
            let result = if typed_refusal.is_none() {
                let result = guard.after(guard_on, &call, result);
                kev_gate.after_tool_result(
                    &call.name,
                    &call.arguments,
                    result,
                    execution_progress == Some(ExecutionProgress::NotSuccessful),
                    kev_soft_nudge,
                    &config.workspace_root,
                    config.eval_events_path.as_deref(),
                )
            } else {
                result
            };
            let mut message = match typed_refusal {
                Some(refusal) => {
                    ConversationMessage::tool_refusal(call.name, Some(call.id), result, refusal)
                }
                None => spill_history::tool_message(&spill, &call.name, Some(call.id), result),
            };
            if let Some(notice) = notice {
                message.content.push_str(&format!("\n{notice}"));
            }
            session.messages.push(message);
            if let Some(feedback) = write_required_off_target_warning {
                pending_feedback = Some(feedback);
            }
        }
        step_wall_clock.stop_structured(config, &options, &time_sinks)?;
        // Issue #1169: a `fresh_per_stage` run resets at a stage boundary after the batch, so a
        // multi-call turn or an upstream invalidation cannot fire it. A batch that left a stage
        // answer unread or a recoverable tool error resets nothing; a reset keeps this batch's answers.
        if !batch_had_recoverable_tool_error
            && !batch_had_unread_stage_answer
            && implementation_completion::structured_stage_completion::reset_session_at_stage_boundary(
                session,
                user_prompt,
                &mut stage_boundary_tracker,
                config,
            )
        {
            // The earlier stage's feedback belongs to its own history, which is gone now.
            pending_feedback = None;
            empty_feedbacks = 0;
            empty_fresh_retry_pending = false;
            // Issue #1275: the reset replaces the history, so the token anchor is gone too.
            compaction_tracker.reset();
        }
        if let Some((feedback, exhausted, no_write_attempts, selected_targets, selection_reason)) =
            write_required_rejection
        {
            pending_feedback = Some(feedback);
            if exhausted {
                stagnation_carryover::record_write_required_exhaustion(escalation_carryover);
                let objective = read_only_objective_excerpt(user_prompt);
                let stop_reason =
                    super::stagnation_escalation::record_write_required_exhaustion_and_render_stop(
                        config,
                        &objective,
                        options.scope.as_str(),
                        options
                            .step_kind
                            .map(RunSessionStepKind::as_str)
                            .unwrap_or(""),
                        options.phase_scope.as_deref(),
                        &selected_targets,
                        &selection_reason,
                        &changed_paths,
                        pressure_state.read_only_streak(),
                        no_write_attempts,
                        tool_call_count,
                        verify_attempts,
                        last_blocking_reason.as_deref(),
                    );
                bail!("{stop_reason}");
            }
            continue;
        }
        turn_events.finish()?;
        let missing_after_batch = missing_paths(&config.workspace_root, &required_paths);
        let may_hint = options.scope == RunSessionScope::MinimalLoop
            && required_paths.is_empty()
            && combined_contract.is_none()
            && !implementation_completion.stage_has_unmet_obligation();
        if batch_read_turn.observe(&mut post_write_completion_tracker, may_hint) {
            pending_feedback = Some(post_write_completion::REPEATED_READ_HINT.to_string());
            continue;
        }
        let batch_reduced_missing_paths = missing_after_batch.len() < missing_before_batch.len();
        if batch_reduced_missing_paths || batch_had_execution_progress {
            artifact_non_edit_streak = 0;
            pressure_inputs.read_only_streak = 0;
            pressure_inputs.no_progress_streak = 0;
            pressure_inputs.anchor_failures = 0;
            pressure_inputs.anchor_target = None;
            pressure_state = transition(pressure_inputs.clone());
            stagnation_carryover::record_streak(
                escalation_carryover,
                pressure_state.read_only_streak(),
            );
            artifact_recovery_state.record_action(if batch_reduced_missing_paths {
                "required_artifact_progress"
            } else {
                "successful_distinct_command"
            });
        } else {
            artifact_non_edit_streak += if batch_non_edit_tools > 0 {
                batch_non_edit_tools
            } else if batch_had_edit {
                1
            } else {
                0
            };
            if batch_had_edit {
                artifact_recovery_state.record_action("edit_without_required_artifact_progress");
            } else if batch_non_edit_tools > 0 {
                artifact_recovery_state.record_action("non_edit_tool");
            }
        }
        if options.scope == RunSessionScope::PlanRunStep
            && !implement_step(&options)
            && !batch_had_edit
            && !batch_had_execution_progress
            && !batch_had_recoverable_tool_error
        {
            pressure_inputs.no_progress_streak =
                pressure_inputs.no_progress_streak.saturating_add(1);
        }
        let hidden_path_pressure = batch_had_hidden_path_feedback && !batch_had_edit;
        let pressure_read_only_batch = batch_all_read_only_tools || hidden_path_pressure;
        if (implement_step(&options) || batch_had_hidden_path_feedback)
            && pressure_read_only_batch
            && (!batch_had_recoverable_tool_error || batch_had_hidden_path_feedback)
        {
            pressure_inputs.read_only_streak = pressure_inputs.read_only_streak.saturating_add(1);
            let anchor_failure = stagnation_carryover::strongest_anchor_failure(
                edit_anchor_recovery_state.strongest_failure(),
                escalation_carryover,
            );
            pressure_inputs.anchor_failures = anchor_failure
                .as_ref()
                .filter(|failure| failure.failure_count > 0 && !failure.path.trim().is_empty())
                .map(|failure| failure.failure_count)
                .unwrap_or_default();
            pressure_inputs.anchor_target = anchor_failure
                .as_ref()
                .filter(|failure| failure.failure_count > 0 && !failure.path.trim().is_empty())
                .map(|failure| failure.path.clone());
            pressure_state = transition(pressure_inputs.clone());
            stagnation_carryover::record_streak(
                escalation_carryover,
                pressure_state.read_only_streak(),
            );
            if pressure_state.feedback_level.is_some()
                && let Some(feedback) =
                    super::read_only_stagnation_feedback::maybe_read_only_stagnation_feedback(
                        config.eval_events_path.as_deref(),
                        &config.workspace_root,
                        &config.profile,
                        user_prompt,
                        pressure_state.read_only_streak(),
                        pressure_inputs.no_progress_streak,
                        &options,
                        &mut write_required_state,
                        &verify_repair_state.pending_error_context,
                        &verify_repair_state.changed_paths_at_failure,
                        &required_paths,
                        &changed_paths,
                        anchor_failure,
                    )
            {
                last_blocking_reason = Some(READ_ONLY_STAGNATION_REASON.to_string());
                pending_feedback = Some(feedback);
                continue;
            }
        } else if !pressure_read_only_batch {
            pressure_inputs.read_only_streak = 0;
            pressure_inputs.anchor_failures = 0;
            pressure_inputs.anchor_target = None;
            pressure_state = transition(pressure_inputs.clone());
            stagnation_carryover::record_streak(
                escalation_carryover,
                pressure_state.read_only_streak(),
            );
        }
        if required_paths.is_empty()
            && options.allows_tool_only_step_completion()
            && !batch_had_recoverable_tool_error
            && !repair_turn_observation::defers_tool_observation_completion(
                &options,
                batch_had_edit,
                &repair_batch_probe,
                &config.workspace_root,
            )
            && !implementation_completion.stage_holds_tool_only_completion()
        {
            step_wall_clock.stop_structured(config, &options, &time_sinks)?;
            eval_events::emit(
                config.eval_events_path.as_deref(),
                json!({
                    "event": "loop_stop",
                    "reason": "step_tool_observation_completed",
                    "tool_calls": tool_call_count,
                }),
            );
            return Ok(RunSessionOutcome {
                final_text: "step tool observation completed".to_string(),
                stop_reason: RunStopReason::AssistantFinal,
                changed_paths,
                iterations: iteration + 1,
                tool_calls: tool_call_count,
                missing_required_paths: Vec::new(),
                missing_capabilities: Vec::new(),
                missing_evidence: Vec::new(),
                missing_obligations: Vec::new(),
                verify_attempts,
                last_blocking_reason,
                last_provider_error,
            });
        }
        implementation_completion.merge_changes(&config.workspace_root, &mut changed_paths);
        if after_tool_completion::required_paths_satisfied_after_tool(
            &config.workspace_root,
            &required_paths,
            &initially_missing_paths,
            write_or_edit_seen || batch_had_execution_progress,
        ) {
            if let Some(feedback) =
                implementation_completion.feedback(config, &options, write_or_edit_seen)
            {
                last_blocking_reason =
                    Some(ImplementationCompletion::blocking_reason(&feedback).to_string());
                pending_feedback = Some(feedback);
                continue;
            }
            let mut import_scan_paths = changed_paths.clone();
            import_scan_paths.extend(required_paths.iter().cloned());
            let missing_imports =
                scan_relative_imports(&config.workspace_root, &import_scan_paths)?;
            if !missing_imports.is_empty() {
                last_blocking_reason = Some("missing relative imports".to_string());
                pending_feedback = Some(format_missing_import_feedback(&missing_imports));
                continue;
            }
            if let Some(contract) = completion_contract
                .as_ref()
                .filter(|_| contract_runtime_enabled)
                .filter(|contract| contract.has_verify())
            {
                if !batch_had_edit {
                    match handle_verify_repair_no_edit(
                        &config.workspace_root,
                        config.eval_events_path.as_deref(),
                        contract,
                        user_prompt,
                        &mut verify_repair_state,
                        &changed_paths,
                        &options,
                    )? {
                        VerifyRepairNoEditOutcome::NoPendingFailure => {}
                        VerifyRepairNoEditOutcome::Feedback(feedback) => {
                            last_blocking_reason = Some("verify repair missing edit".to_string());
                            pending_feedback = Some(feedback);
                            continue;
                        }
                        VerifyRepairNoEditOutcome::ObservationIncomplete(observation) => {
                            step_wall_clock.stop_structured(config, &options, &time_sinks)?;
                            return Ok(RunSessionOutcome {
                                final_text: format!(
                                    "completion contract observed incomplete: {}",
                                    observation.primary_reason
                                ),
                                stop_reason: RunStopReason::CompletionContractObservedIncomplete,
                                changed_paths,
                                iterations: iteration + 1,
                                tool_calls: tool_call_count,
                                missing_required_paths: observation.missing_paths,
                                missing_capabilities: observation.missing_capabilities,
                                missing_evidence: observation.missing_evidence,
                                missing_obligations: observation.missing_obligations,
                                verify_attempts,
                                last_blocking_reason,
                                last_provider_error,
                            });
                        }
                    }
                }
                step_wall_clock.stop_structured(config, &options, &time_sinks)?;
                let verify_started = Instant::now();
                let contract_outcome = step_wall_clock.run_verification(
                    verify_started,
                    config,
                    &options,
                    &mut time_sinks,
                    |pre_terminal| {
                        stage_wall_clock::verify_completion_contract_with_enforcement(
                            &config.workspace_root,
                            config.eval_events_path.as_deref(),
                            contract,
                            user_prompt,
                            &mut verify_attempts,
                            verify_repair_state.pending_signature.as_ref(),
                            verify_repair_state.pending_target,
                            &verify_repair_state.changed_paths_at_failure,
                            &changed_paths,
                            &batch_changed_paths,
                            batch_had_edit,
                            options.dependency_setup_authority,
                            config.offline,
                            &config.profile,
                            &options,
                            None,
                            pre_terminal,
                        )
                    },
                )?;
                match map_contract_outcome(
                    ContractSite::AfterToolBatch,
                    contract_outcome,
                    &required_paths,
                    verify_attempts,
                ) {
                    ContractTransition::Stop(stop) => {
                        stop.emit(config.eval_events_path.as_deref());
                        return Ok(stop.into_outcome(
                            changed_paths,
                            iteration + 1,
                            tool_call_count,
                            verify_attempts,
                            last_blocking_reason,
                            last_provider_error,
                        ));
                    }
                    ContractTransition::Repair(repair) => {
                        if repair.pop_reply {
                            session.messages.pop();
                        }
                        last_blocking_reason = Some("completion verify failed".to_string());
                        let feedback = repair.apply(&mut verify_repair_state, &changed_paths);
                        pending_feedback = Some(
                            super::route_unbound_recovery::feedback_or_route_unbound_recovery(
                                &mut route_unbound_recovery_state,
                                &mut write_required_state,
                                &config.workspace_root,
                                config.eval_events_path.as_deref(),
                                &contract.runtime_acceptance_report_for_run(
                                    &config.workspace_root,
                                    &config.profile,
                                ),
                                feedback,
                            ),
                        );
                        continue;
                    }
                }
            }
            if options.contract_enforcement == ContractEnforcement::Enforce
                && let Some(gate) = step_capability_gate.as_ref()
                && let Some(feedback) = gate.maybe_feedback(
                    &config.workspace_root,
                    config.eval_events_path.as_deref(),
                    &required_paths,
                    &config.profile,
                )
            {
                last_blocking_reason = Some("capability evidence missing".to_string());
                pending_feedback = Some(feedback);
                continue;
            }
            step_wall_clock.stop_structured(config, &options, &time_sinks)?;
            if let Some(stop) = after_tool_completion::stop(
                config.eval_events_path.as_deref(),
                &options,
                &required_paths,
                after_tool_completion::changed(&changed_paths, config, &implementation_completion),
            ) {
                return Ok(stop.into_outcome(
                    changed_paths,
                    iteration + 1,
                    tool_call_count,
                    verify_attempts,
                    last_blocking_reason,
                    last_provider_error,
                ));
            }
        }
        // Clear stale verify-repair state after an edit that contract verify does not cover.
        verify_repair_state.settle(
            batch_had_edit,
            contract_runtime_enabled,
            &completion_contract,
        );
        let mut missing = missing_after_batch;
        if !missing.is_empty()
            && remaining_iterations <= SETUP_SCAFFOLD_COMPLETION_REMAINING_THRESHOLD
        {
            maybe_complete_setup_scaffold(
                config,
                &options,
                user_prompt,
                &missing,
                SetupScaffoldCompletionTrigger::BudgetLow,
                &mut changed_paths,
            )?;
            missing = missing_paths(&config.workspace_root, &required_paths);
            if missing.is_empty() {
                step_wall_clock.stop_structured(config, &options, &time_sinks)?;
                return Ok(stop_for_required_artifacts_satisfied(
                    config,
                    &required_paths,
                    RequiredArtifactsStop {
                        changed_paths,
                        iterations: iterations_used,
                        tool_calls: tool_call_count,
                        verify_attempts,
                        last_blocking_reason,
                        last_provider_error,
                    },
                ));
            }
        }
        if maybe_rescue_artifact_recovery_exhaustion(
            config,
            &options,
            user_prompt,
            ArtifactRecoveryRescueInput {
                state: &artifact_recovery_state,
                non_edit_streak: artifact_non_edit_streak,
                enabled: artifact_recovery_enabled,
                missing_paths: &missing,
            },
            &mut changed_paths,
        )? {
            missing = missing_paths(&config.workspace_root, &required_paths);
            if missing.is_empty() {
                step_wall_clock.stop_structured(config, &options, &time_sinks)?;
                return Ok(stop_for_required_artifacts_satisfied(
                    config,
                    &required_paths,
                    RequiredArtifactsStop {
                        changed_paths,
                        iterations: iterations_used,
                        tool_calls: tool_call_count,
                        verify_attempts,
                        last_blocking_reason,
                        last_provider_error,
                    },
                ));
            }
        }
        if let Some(feedback) = maybe_artifact_recovery_feedback(
            &mut artifact_recovery_state,
            &mut artifact_non_edit_streak,
            ArtifactRecoveryFeedbackContext {
                eval_events_path: config.eval_events_path.as_deref(),
                enabled: artifact_recovery_enabled,
                missing_paths: &missing,
                required_paths: &required_paths,
                contract: completion_contract
                    .as_ref()
                    .filter(|_| contract_runtime_enabled),
                root: &config.workspace_root,
            },
        )? {
            last_blocking_reason = Some("artifact creation stalled".to_string());
            pending_feedback = Some(feedback);
            continue;
        }
    }
    plan.note_budget_exhausted();
    budget_closing.note_budget_exhausted();
    let mut missing = missing_paths(&config.workspace_root, &required_paths);
    if last_blocking_reason.is_none() {
        last_blocking_reason = post_write_completion_tracker.environment_failure_reason();
    }
    if !missing.is_empty() {
        maybe_complete_setup_scaffold(
            config,
            &options,
            user_prompt,
            &missing,
            SetupScaffoldCompletionTrigger::Exhausted,
            &mut changed_paths,
        )?;
        missing = missing_paths(&config.workspace_root, &required_paths);
        if missing.is_empty() {
            step_wall_clock.stop_structured(config, &options, &time_sinks)?;
            return Ok(stop_for_required_artifacts_satisfied(
                config,
                &required_paths,
                RequiredArtifactsStop {
                    changed_paths,
                    iterations: iteration_limit,
                    tool_calls: tool_call_count,
                    verify_attempts,
                    last_blocking_reason,
                    last_provider_error,
                },
            ));
        }
    }
    let non_scaffold_missing = non_scaffold_missing_paths(config, &missing);
    let artifact_stagnation_feedback_count = artifact_recovery_state.target_attempts;
    let mut exhaustion_context = verify_repair_state.pending_error_context.clone();
    let pending_contract_keys = pending_contract_keys_from_error_context(&exhaustion_context);
    let capability_exhaustion_reason = if missing.is_empty() {
        super::feedback::capability_evidence_unresolved_reason(&pending_contract_keys)
    } else {
        None
    };
    pressure_inputs.missing_paths_present = !missing.is_empty();
    pressure_inputs.missing_evidence_present = capability_exhaustion_reason.is_some();
    pressure_inputs.blocking_reason_present = last_blocking_reason.is_some();
    pressure_inputs.provider_error_present = last_provider_error.is_some();
    pressure_inputs.remaining_budget = 0;
    pressure_state = transition(pressure_inputs.clone());
    let pressure_terminal_reason = super::repair_pressure::exhaustion_reason(&pressure_inputs);
    let read_only_stagnation_reason = matches!(
        pressure_terminal_reason,
        Some(PressureTerminalReason::ReadOnlyLoop)
    )
    .then(|| READ_ONLY_STAGNATION_REASON.to_string());
    let no_progress_stagnation_reason = matches!(
        pressure_terminal_reason,
        Some(PressureTerminalReason::NoProgressRecorded)
    )
    .then(|| {
        workspace_progress
            .exhaustion_reason(&config.workspace_root)
            .to_string()
    });
    let reason = if !non_scaffold_missing.is_empty() {
        "artifact_follow_through_exhausted".to_string()
    } else if let Some(reason) = &capability_exhaustion_reason {
        reason.clone()
    } else if let Some(reason) = &read_only_stagnation_reason {
        reason.clone()
    } else if let Some(reason) = &no_progress_stagnation_reason {
        reason.clone()
    } else if missing.is_empty() {
        "loop_progress_exhausted".to_string()
    } else {
        "scaffold_artifact_follow_through_exhausted".to_string()
    };
    let loop_stop_event = json!({
            "event": "loop_stop",
            "reason": reason.clone(),
            "missing_paths": missing,
            "non_scaffold_missing_paths": non_scaffold_missing.clone(),
            "missing_capabilities": exhaustion_context.missing_capabilities.clone(),
            "missing_evidence": exhaustion_context.missing_evidence.clone(),
            "missing_obligations": exhaustion_context.missing_obligations.clone(),
            "artifact_stagnation_feedback_count": artifact_stagnation_feedback_count,
            "read_only_streak": pressure_state.read_only_streak(),
            "verify_attempts": verify_attempts,
            "last_blocking_reason": last_blocking_reason,
            "last_provider_error": last_provider_error.as_deref().map(eval_events::body_snippet),
    });
    let loop_stop_event = budget_observation.with_fields(loop_stop_event, iteration_limit);
    eval_events::emit(config.eval_events_path.as_deref(), loop_stop_event);
    if !non_scaffold_missing.is_empty() {
        bail!(
            "artifact_follow_through_exhausted: missing expected paths: {}; artifact_stagnation_feedback_count: {}",
            non_scaffold_missing.join(", "),
            artifact_stagnation_feedback_count
        );
    }
    if let Some(reason) = capability_exhaustion_reason {
        if exhaustion_context.repair_target.is_none() {
            exhaustion_context.repair_target = Some("required_evidence_missing".to_string());
        }
        return Err(RunSessionError::new(reason, exhaustion_context).into());
    }
    if let Some(reason) = read_only_stagnation_reason {
        let objective = read_only_objective_excerpt(user_prompt);
        bail!("{reason}: objective: {objective}");
    }
    if let Some(reason) = no_progress_stagnation_reason {
        let objective = read_only_objective_excerpt(user_prompt);
        bail!("{reason}: objective: {objective}");
    }
    let blocker = if missing.is_empty() {
        last_blocking_reason
            .as_deref()
            .unwrap_or("progress stalled without a recorded artifact, capability, environment, or tool blocker")
            .to_string()
    } else {
        format!("missing scaffold paths: {}", missing.join(", "))
    };
    if exhaustion_context.is_empty() {
        bail!("{reason}: {blocker}")
    }
    Err(RunSessionError::new(format!("{reason}: {blocker}"), exhaustion_context).into())
}

fn pending_contract_keys_from_error_context(context: &RunSessionErrorContext) -> Vec<String> {
    let mut keys = Vec::new();
    for key in &context.missing_capabilities {
        push_unique(&mut keys, key.clone());
    }
    for key in &context.missing_evidence {
        push_unique(&mut keys, key.clone());
    }
    for key in &context.missing_obligations {
        push_unique(&mut keys, key.clone());
    }
    keys
}

fn missing_paths(root: &std::path::Path, required_paths: &[String]) -> Vec<String> {
    required_paths
        .iter()
        .filter(|path| resolve_existing(root, path).is_err())
        .cloned()
        .collect()
}

fn non_scaffold_missing_paths(config: &Config, missing_paths: &[String]) -> Vec<String> {
    let runtime = resolve_profile_runtime(&config.profile);
    let scaffold_paths = runtime
        .setup_scaffold_paths(&config.workspace_root)
        .into_iter()
        .collect::<BTreeSet<_>>();
    missing_paths
        .iter()
        .filter(|path| {
            !scaffold_paths.contains(*path) && !runtime.is_entrypoint_scaffold_path(path)
        })
        .cloned()
        .collect()
}

fn maybe_complete_setup_scaffold(
    config: &Config,
    options: &RunSessionOptions,
    user_prompt: &str,
    missing_paths: &[String],
    trigger: SetupScaffoldCompletionTrigger,
    changed_paths: &mut Vec<String>,
) -> anyhow::Result<Vec<String>> {
    if !setup_scaffold_completion_applicable(config, options, user_prompt, missing_paths) {
        return Ok(Vec::new());
    }
    let created = resolve_profile_runtime(&config.profile)
        .complete_scaffold(&config.workspace_root, missing_paths)?;
    if created.is_empty() {
        return Ok(created);
    }
    for path in &created {
        if !changed_paths.contains(path) {
            changed_paths.push(path.clone());
        }
    }
    eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "setup_scaffold_completed",
            "paths": created,
            "trigger": trigger.as_str(),
            "profile": config.profile,
            "session_scope": options.scope.as_str(),
            "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
            "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
        }),
    );
    Ok(created)
}

fn setup_scaffold_completion_applicable(
    config: &Config,
    options: &RunSessionOptions,
    user_prompt: &str,
    missing_paths: &[String],
) -> bool {
    if missing_paths.is_empty() || !setup_step_or_phase(options, user_prompt) {
        return false;
    }
    let runtime = resolve_profile_runtime(&config.profile);
    let scaffold_paths = runtime
        .setup_scaffold_paths(&config.workspace_root)
        .into_iter()
        .collect::<BTreeSet<_>>();
    if scaffold_paths.is_empty() {
        return false;
    }
    missing_paths
        .iter()
        .all(|path| scaffold_paths.contains(path) || runtime.is_entrypoint_scaffold_path(path))
}

struct ArtifactRecoveryRescueInput<'a> {
    state: &'a ArtifactRecoveryState,
    non_edit_streak: usize,
    enabled: bool,
    missing_paths: &'a [String],
}

fn maybe_rescue_artifact_recovery_exhaustion(
    config: &Config,
    options: &RunSessionOptions,
    user_prompt: &str,
    input: ArtifactRecoveryRescueInput<'_>,
    changed_paths: &mut Vec<String>,
) -> anyhow::Result<bool> {
    if !input.enabled
        || input.missing_paths.is_empty()
        || input.non_edit_streak < ARTIFACT_NON_EDIT_STAGNATION_THRESHOLD
        || input.state.target_attempts < ARTIFACT_RECOVERY_ATTEMPT_LIMIT
    {
        return Ok(false);
    }
    let created = maybe_complete_setup_scaffold(
        config,
        options,
        user_prompt,
        input.missing_paths,
        SetupScaffoldCompletionTrigger::Exhausted,
        changed_paths,
    )?;
    Ok(!created.is_empty())
}

fn setup_step_or_phase(options: &RunSessionOptions, user_prompt: &str) -> bool {
    if options.step_kind == Some(RunSessionStepKind::Setup) {
        return true;
    }
    if options.step_kind != Some(RunSessionStepKind::Implement) {
        return false;
    }
    let lower = format!(
        "{}\n{}",
        options.phase_scope.as_deref().unwrap_or(""),
        user_prompt
    )
    .to_ascii_lowercase();
    [
        "setup",
        "set up",
        "scaffold",
        "initialize",
        "initialise",
        "init",
    ]
    .iter()
    .any(|token| lower.contains(token))
}

struct RequiredArtifactsStop {
    changed_paths: Vec<String>,
    iterations: usize,
    tool_calls: usize,
    verify_attempts: usize,
    last_blocking_reason: Option<String>,
    last_provider_error: Option<String>,
}

fn stop_for_required_artifacts_satisfied(
    config: &Config,
    required_paths: &[String],
    stop: RequiredArtifactsStop,
) -> RunSessionOutcome {
    eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "loop_stop",
            "reason": "required_artifacts_satisfied_after_tool",
            "required_paths": required_paths,
        }),
    );
    RunSessionOutcome {
        final_text: format!(
            "required artifacts satisfied: {}",
            required_paths.join(", ")
        ),
        stop_reason: RunStopReason::RequiredArtifactsSatisfiedAfterTool,
        changed_paths: stop.changed_paths,
        iterations: stop.iterations,
        tool_calls: stop.tool_calls,
        missing_required_paths: Vec::new(),
        missing_capabilities: Vec::new(),
        missing_evidence: Vec::new(),
        missing_obligations: Vec::new(),
        verify_attempts: stop.verify_attempts,
        last_blocking_reason: stop.last_blocking_reason,
        last_provider_error: stop.last_provider_error,
    }
}

#[derive(Debug, Clone)]
struct StepCapabilityGate {
    required_capabilities: Vec<String>,
    required_evidence: Vec<String>,
}

impl StepCapabilityGate {
    fn from_prompt(prompt: &str, options: &RunSessionOptions) -> Option<Self> {
        if options.scope != RunSessionScope::PlanRunStep
            || options.step_kind != Some(RunSessionStepKind::Implement)
        {
            return None;
        }
        let required_capabilities =
            parse_prompt_bullet_section(prompt, "Required final capabilities:");
        let required_evidence = parse_prompt_bullet_section(prompt, "Required final evidence:")
            .into_iter()
            .filter(|evidence| capability_step_evidence(evidence))
            .collect::<Vec<_>>();
        if !required_capabilities
            .iter()
            .any(|capability| interactive_capability(capability))
            && !required_evidence
                .iter()
                .any(|evidence| interactive_evidence(evidence))
        {
            return None;
        }
        Some(Self {
            required_capabilities,
            required_evidence,
        })
    }

    fn maybe_feedback(
        &self,
        root: &Path,
        eval_events_path: Option<&Path>,
        required_paths: &[String],
        run_profile: &str,
    ) -> Option<String> {
        let report = verify_runtime_acceptance_with_browser_source_and_hints(
            root,
            required_paths,
            &[],
            &self.required_capabilities,
            &self.required_evidence,
            &["implementation".to_string()],
            &[],
            BrowserEvidenceSource::Dirs(&[]),
            &[],
            run_profile,
        );
        eval_events::emit(
            eval_events_path,
            json!({
                "event": "step_capability_evidence_check",
                "ok": report.passed,
                "required_capabilities": self.required_capabilities.clone(),
                "required_evidence": self.required_evidence.clone(),
                "missing_capabilities": report.missing_capabilities.clone(),
                "missing_evidence": report.missing_evidence.clone(),
                "missing_obligations": report.missing_obligations.clone(),
                "weak_evidence": report.weak_evidence.clone(),
                "browser_readiness_status": report.browser_readiness_status.clone(),
                "browser_readiness_evidence_path": report.browser_readiness_evidence_path.clone(),
                "interaction_evidence_status": report.interaction_evidence_status.clone(),
                "interaction_evidence_path": report.interaction_evidence_path.clone(),
                "primary_reason": eval_events::body_snippet(&report.primary_reason),
            }),
        );
        if report.passed {
            return None;
        }
        Some(super::feedback::missing_capability_evidence(
            &report.missing_evidence,
            &report.missing_capabilities,
        ))
    }
}

fn parse_prompt_bullet_section(prompt: &str, header: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_section = false;
    for line in prompt.lines() {
        let trimmed = line.trim();
        if trimmed == header {
            in_section = true;
            continue;
        }
        if !in_section {
            continue;
        }
        if trimmed.is_empty() {
            if out.is_empty() {
                continue;
            }
            break;
        }
        let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        else {
            break;
        };
        let item = item.trim();
        if !item.is_empty() && item != "none" {
            out.push(item.to_string());
        }
    }
    out
}

fn interactive_capability(capability: &str) -> bool {
    matches!(
        capability.trim(),
        "browser_interaction"
            | "playable_ui"
            | "stateful_interaction"
            | "start_or_restart_flow"
            | "player_control"
            | "adversary_or_challenge"
            | "progression_or_score"
            | "failure_or_collision_rule"
            | "user_input_or_action"
            | "visible_state_change"
    )
}

fn capability_step_evidence(evidence: &str) -> bool {
    !matches!(
        evidence.trim(),
        "nextjs_route_evidence" | "build_command_or_dependency_missing_boundary"
    )
}

fn interactive_evidence(evidence: &str) -> bool {
    matches!(
        evidence.trim(),
        "interactive_ui_source_evidence"
            | "non_static_screen_evidence"
            | "visible_interactive_surface_evidence"
            | "user_input_handler_evidence"
            | "stateful_update_evidence"
            | "challenge_or_adversary_evidence"
            | "score_or_progression_evidence"
            | "failure_or_collision_evidence"
            | "restart_or_recoverable_state_evidence"
    )
}

#[derive(Debug, Clone)]
struct RequiredPathSources {
    explicit_required_paths: Vec<String>,
    prompt_extracted_paths: Vec<String>,
    completion_contract_paths: Vec<String>,
    effective_required_paths: Vec<String>,
}

fn effective_required_path_sources(
    root: &Path,
    explicit: &[String],
    prompt: &str,
    contract_paths: &[String],
    options: &RunSessionOptions,
) -> RequiredPathSources {
    let prompt_extracted_paths = if options.prompt_artifact_extraction_enabled() {
        extract_requested_artifact_paths(root, prompt)
    } else {
        Vec::new()
    };
    let completion_contract_paths = if options.contract_path_merge_enabled() {
        contract_paths.to_vec()
    } else {
        Vec::new()
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for path in explicit.iter().cloned() {
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    for path in prompt_extracted_paths.iter().cloned() {
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    for path in completion_contract_paths.iter().cloned() {
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    RequiredPathSources {
        explicit_required_paths: explicit.to_vec(),
        prompt_extracted_paths,
        completion_contract_paths,
        effective_required_paths: out,
    }
}

fn tool_context_expected_paths(
    required_paths: &[String],
    options: &RunSessionOptions,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for path in required_paths
        .iter()
        .chain(options.path_fallback_candidates.iter())
    {
        if seen.insert(path.clone()) {
            out.push(path.clone());
        }
    }
    out
}

fn emit_step_obligation_scope(
    eval_events_path: Option<&Path>,
    options: &RunSessionOptions,
    sources: &RequiredPathSources,
    initially_missing_paths: &[String],
) {
    eval_events::emit(
        eval_events_path,
        json!({
            "event": "step_obligation_scope",
            "session_scope": options.scope.as_str(),
            "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
            "explicit_required_paths": sources.explicit_required_paths.clone(),
            "prompt_extracted_paths_enabled": options.prompt_artifact_extraction_enabled(),
            "prompt_extracted_paths": sources.prompt_extracted_paths.clone(),
            "completion_contract_path_merge_enabled": options.contract_path_merge_enabled(),
            "completion_contract_verification_enabled": options.contract_runtime_enabled(),
            "contract_enforcement": options.contract_enforcement_label(),
            "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
            "completion_contract_paths": sources.completion_contract_paths.clone(),
            "effective_required_paths": sources.effective_required_paths.clone(),
            "initially_missing_paths": initially_missing_paths,
            "contract_paths_merged": options.contract_path_merge_enabled()
                && !sources.completion_contract_paths.is_empty(),
        }),
    );
}

#[cfg(test)]
#[allow(clippy::too_many_arguments, reason = "borrows loop state, no ctx type")]
fn verify_completion_contract(
    root: &Path,
    eval_events_path: Option<&Path>,
    contract: &CompletionContract,
    goal: &str,
    verify_attempts: &mut usize,
    previous_signature: Option<&VerificationSignature>,
    previous_target: Option<RepairTarget>,
    changed_paths_before: &[String],
    changed_paths_after: &[String],
    repair_turn_changed_paths: &[String],
    had_edit: bool,
    setup_authority: NodeDependencySetupAuthority,
    offline: bool,
) -> anyhow::Result<Option<VerifyFailureFeedback>> {
    let options = RunSessionOptions::default();
    match verify_completion_contract_with_enforcement(
        root,
        eval_events_path,
        contract,
        goal,
        verify_attempts,
        previous_signature,
        previous_target,
        changed_paths_before,
        changed_paths_after,
        repair_turn_changed_paths,
        had_edit,
        setup_authority,
        offline,
        &options,
        None,
    )? {
        ContractVerificationOutcome::Satisfied => Ok(None),
        ContractVerificationOutcome::NeedsRepair(feedback) => Ok(Some(feedback)),
        ContractVerificationOutcome::ObservationIncomplete(_) => {
            unreachable!("default completion contract enforcement cannot observe")
        }
    }
}

#[allow(clippy::too_many_arguments, reason = "same borrows plus enforcement")]
fn verify_completion_contract_with_enforcement(
    root: &Path,
    eval_events_path: Option<&Path>,
    contract: &CompletionContract,
    goal: &str,
    verify_attempts: &mut usize,
    previous_signature: Option<&VerificationSignature>,
    previous_target: Option<RepairTarget>,
    changed_paths_before: &[String],
    changed_paths_after: &[String],
    repair_turn_changed_paths: &[String],
    had_edit: bool,
    setup_authority: NodeDependencySetupAuthority,
    offline: bool,
    options: &RunSessionOptions,
    pre_terminal: Option<&mut dyn FnMut() -> anyhow::Result<()>>,
) -> anyhow::Result<ContractVerificationOutcome> {
    stage_wall_clock::verify_completion_contract_with_enforcement(
        root,
        eval_events_path,
        contract,
        goal,
        verify_attempts,
        previous_signature,
        previous_target,
        changed_paths_before,
        changed_paths_after,
        repair_turn_changed_paths,
        had_edit,
        setup_authority,
        offline,
        "",
        options,
        None,
        pre_terminal,
    )
}

fn emit_contract_observation_incomplete(
    eval_events_path: Option<&Path>,
    options: &RunSessionOptions,
    contract: &CompletionContract,
    observation: &ContractObservation,
    verify_attempts: usize,
    reason: &str,
    blocked_requirements: &[String],
) {
    eval_events::emit(
        eval_events_path,
        json!({
            "event": "contract_observation_incomplete",
            "contract_enforcement": options.contract_enforcement_label(),
            "session_scope": options.scope.as_str(),
            "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
            "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
            "verify_attempts": verify_attempts,
            "repair_cap": contract.verify_repair_cap,
            "reason": reason,
            "required_paths": contract.required_paths.clone(),
            "missing_paths": observation.missing_paths.clone(),
            "required_capabilities": contract.required_capabilities.clone(),
            "required_evidence": contract.required_evidence.clone(),
            "required_obligations": contract.required_obligations.clone(),
            "missing_capabilities": observation.missing_capabilities.clone(),
            "missing_evidence": observation.missing_evidence.clone(),
            "missing_obligations": observation.missing_obligations.clone(),
            "primary_reason": eval_events::body_snippet(&observation.primary_reason),
            "blocked_requirements": blocked_requirements,
        }),
    );
    eval_events::emit(
        eval_events_path,
        json!({
            "event": "loop_stop",
            "reason": "contract_observation_incomplete",
            "contract_enforcement": options.contract_enforcement_label(),
            "session_scope": options.scope.as_str(),
            "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
            "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
            "verify_attempts": verify_attempts,
            "missing_paths": observation.missing_paths.clone(),
            "missing_capabilities": observation.missing_capabilities.clone(),
            "missing_evidence": observation.missing_evidence.clone(),
            "missing_obligations": observation.missing_obligations.clone(),
            "primary_reason": eval_events::body_snippet(&observation.primary_reason),
        }),
    );
}

fn reachability_action_labels(reachability: &RepairReachability) -> Vec<&'static str> {
    reachability
        .viable_actions
        .iter()
        .map(|action| action.as_str())
        .collect()
}

fn emit_empty_response_escalation(
    config: &Config,
    options: &RunSessionOptions,
    stage: &str,
    attempt: usize,
) {
    eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "empty_response_escalation",
            "stage": stage,
            "attempt": attempt,
            "session_scope": options.scope.as_str(),
            "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
            "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
        }),
    );
}

fn extract_elapsed_ms(message: &str) -> Option<u64> {
    message.lines().find_map(|line| {
        let value = line.trim().strip_prefix("elapsed_ms:")?.trim();
        value.parse::<u64>().ok()
    })
}

/// Issue #1192: the seconds the timeout event and stop reason report. A call
/// that ended on a stream deadline names that bound; otherwise it is the
/// `chat_timeout_secs` cap.
fn timeout_secs(config: &Config, fired: Option<crate::providers::stream_deadline::Fired>) -> u64 {
    fired
        .map(|fired| fired.secs)
        .unwrap_or(config.chat_timeout_secs)
}

fn emit_provider_turn_timeout(
    config: &Config,
    options: &RunSessionOptions,
    attempt: usize,
    terminal: bool,
    fired: Option<crate::providers::stream_deadline::Fired>,
) {
    let mut value = json!({
        "event": "provider_turn_timeout",
        "classification": "provider_turn_timeout",
        "attempt": attempt,
        "retry_limit": 1,
        "terminal": terminal,
        "timeout_secs": timeout_secs(config, fired),
        "next_action": if terminal { "terminal_handoff" } else { "retry_once" },
        "session_scope": options.scope.as_str(),
        "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
        "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
    });
    // Additive only, and only when a stream deadline fired: an unset turn keeps
    // the exact event shape it had.
    if let Some(source) = fired.and_then(|fired| fired.timeout_source()) {
        value["timeout_source"] = json!(source);
    }
    eval_events::emit(config.eval_events_path.as_deref(), value);
}

#[allow(clippy::too_many_arguments, reason = "stop fields mirror loop vars")]
fn stop_for_provider_turn_timeout(
    config: &Config,
    user_prompt: &str,
    options: &RunSessionOptions,
    changed_paths: &[String],
    verify_attempts: usize,
    tool_calls: usize,
    last_blocking_reason: Option<String>,
    timeout_count: usize,
    elapsed: Duration,
    streamed_terminal: bool,
    fired: Option<crate::providers::stream_deadline::Fired>,
) -> anyhow::Result<RunSessionOutcome> {
    let failure_kind = "provider_turn_timeout";
    let recovery_paths = save_provider_turn_timeout_handoff(
        config,
        user_prompt,
        options,
        changed_paths,
        streamed_terminal,
        fired,
    );
    let elapsed_ms = elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
    let timeout_secs = timeout_secs(config, fired);
    eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "loop_stop",
            "reason": failure_kind,
            "missing_paths": [],
            "verify_attempts": verify_attempts,
            "tool_calls": tool_calls,
            "provider_turn_timeout_count": timeout_count,
            "provider_turn_elapsed_ms": elapsed_ms,
            "provider_turn_timeout_secs": timeout_secs,
            "last_blocking_reason": last_blocking_reason,
            "last_provider_error": failure_kind,
            "session_scope": options.scope.as_str(),
            "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
            "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
            "recovery_prompt_path": recovery_paths
                .as_ref()
                .map(|paths| paths.prompt_path.as_str())
                .unwrap_or(""),
            "recovery_ultra_plan_path": recovery_paths
                .as_ref()
                .map(|paths| paths.yaml_path.as_str())
                .unwrap_or(""),
            "recovery_yaml_missing": recovery_paths.is_none(),
        }),
    );
    bail!(render_minimal_recovery_stop_reason(
        format!(
            "{failure_kind}: provider turn exceeded the configured wall-clock cap {} (timeout_secs={}, elapsed_ms={elapsed_ms})",
            if streamed_terminal {
                "after partial output"
            } else {
                "after one retry"
            },
            timeout_secs
        ),
        recovery_paths.as_ref(),
    ))
}

fn save_provider_turn_timeout_handoff(
    config: &Config,
    user_prompt: &str,
    options: &RunSessionOptions,
    changed_paths: &[String],
    streamed_terminal: bool,
    fired: Option<crate::providers::stream_deadline::Fired>,
) -> Option<MinimalRecoveryPaths> {
    let failure_kind = "provider_turn_timeout";
    let profile = if config.profile.trim().is_empty() {
        "generic"
    } else {
        config.profile.as_str()
    };
    let failed_phase = options
        .phase_scope
        .clone()
        .or_else(|| Some("minimal-loop".to_string()));
    let failed_step = options
        .step_kind
        .map(|kind| kind.as_str().to_string())
        .or_else(|| Some("model-call".to_string()));
    // Issue #1156: a streamed turn that ended after its first chunk is one
    // turn, not the twice-exceeded cap of the retry path, so its handoff says
    // what happened instead of claiming two attempts.
    let fired_secs = timeout_secs(config, fired);
    let failure_evidence = if streamed_terminal {
        format!(
            "provider_turn_timeout: provider exceeded configured wall-clock cap of {fired_secs}s after partial output"
        )
    } else {
        format!(
            "provider_turn_timeout: provider exceeded configured wall-clock cap of {fired_secs}s twice"
        )
    };
    let handoff = crate::planner::repair::RecoveryHandoff {
        profile: profile.to_string(),
        original_goal: user_prompt.to_string(),
        failed_phase,
        failed_step,
        failure_kind: failure_kind.to_string(),
        failure_evidence: vec![
            failure_evidence,
            "The run terminated honestly instead of requiring human interruption.".to_string(),
        ],
        missing_paths: Vec::new(),
        missing_capabilities: Vec::new(),
        verify_commands: Vec::new(),
        changed_paths: changed_paths.to_vec(),
        repair_targets: vec!["retry_with_bounded_provider_turns".to_string()],
    };
    let prompt_path = match crate::planner::repair::save_ultra_recovery_prompt(
        &config.workspace_root,
        "provider-turn-timeout",
        &handoff,
    ) {
        Ok(path) => path,
        Err(err) => {
            eval_events::emit(
                config.eval_events_path.as_deref(),
                json!({
                    "event": "recovery_prompt_save_failed",
                    "recovery_handoff_kind": failure_kind,
                    "reason": eval_events::body_snippet(&err.to_string()),
                    "status": "incomplete",
                }),
            );
            return None;
        }
    };
    let yaml_path = match crate::planner::repair::save_recovery_ultra_plan(
        &config.workspace_root,
        "provider-turn-timeout",
        &handoff,
    ) {
        Ok(path) => path,
        Err(err) => {
            let prompt_display =
                crate::planner::repair::workspace_relative_handoff_path(&prompt_path);
            eval_events::emit(
                config.eval_events_path.as_deref(),
                json!({
                    "event": "recovery_ultra_plan_save_failed",
                    "recovery_handoff_kind": failure_kind,
                    "recovery_prompt_path": prompt_display,
                    "reason": eval_events::body_snippet(&err.to_string()),
                    "recovery_yaml_missing": true,
                    "status": "incomplete",
                }),
            );
            return None;
        }
    };
    let suggested_prompt_command =
        crate::planner::repair::suggested_ultra_recovery_command(&prompt_path, profile);
    let suggested_yaml_command =
        crate::planner::repair::suggested_recovery_ultra_plan_command(&yaml_path);
    let prompt_display = crate::planner::repair::workspace_relative_handoff_path(&prompt_path);
    let yaml_display = crate::planner::repair::workspace_relative_handoff_path(&yaml_path);
    eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "recovery_prompt_saved",
            "recovery_handoff_kind": failure_kind,
            "recovery_prompt_path": &prompt_display,
            "recovery_ultra_plan_path": &yaml_display,
            "recovery_yaml_missing": false,
            "recovery_yaml_roundtrip_ok": true,
            "suggested_recovery_command": suggested_prompt_command,
            "suggested_recovery_yaml_command": suggested_yaml_command,
            "recovery_profile": profile,
            "local_repair_exhausted": true,
            "failure_kind": failure_kind,
            "status": "incomplete",
        }),
    );
    Some(MinimalRecoveryPaths {
        prompt_path: prompt_display,
        yaml_path: yaml_display,
        suggested_prompt_command,
        suggested_yaml_command,
    })
}

#[allow(clippy::too_many_arguments, reason = "stop fields mirror loop vars")]
fn stop_for_model_empty_response(
    config: &Config,
    user_prompt: &str,
    options: &RunSessionOptions,
    changed_paths: &[String],
    verify_attempts: usize,
    tool_calls: usize,
    last_blocking_reason: Option<String>,
    last_provider_error: Option<String>,
    empty_response_count: usize,
) -> anyhow::Result<RunSessionOutcome> {
    let failure_kind = "model_empty_response";
    let recovery_paths = save_model_empty_response_handoff(
        config,
        user_prompt,
        options,
        changed_paths,
        empty_response_count,
    );
    eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "loop_stop",
            "reason": failure_kind,
            "missing_paths": [],
            "verify_attempts": verify_attempts,
            "tool_calls": tool_calls,
            "empty_response_count": empty_response_count,
            "last_blocking_reason": last_blocking_reason,
            "last_provider_error": last_provider_error.as_deref().map(eval_events::body_snippet),
            "session_scope": options.scope.as_str(),
            "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
            "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
            "recovery_prompt_path": recovery_paths
                .as_ref()
                .map(|paths| paths.prompt_path.as_str())
                .unwrap_or(""),
            "recovery_ultra_plan_path": recovery_paths
                .as_ref()
                .map(|paths| paths.yaml_path.as_str())
                .unwrap_or(""),
            "recovery_yaml_missing": recovery_paths.is_none(),
        }),
    );
    bail!(render_minimal_recovery_stop_reason(
        format!(
            "{failure_kind}: assistant returned empty responses after bounded recovery ({empty_response_count})"
        ),
        recovery_paths.as_ref(),
    ))
}

fn save_model_empty_response_handoff(
    config: &Config,
    user_prompt: &str,
    options: &RunSessionOptions,
    changed_paths: &[String],
    empty_response_count: usize,
) -> Option<MinimalRecoveryPaths> {
    let failure_kind = "model_empty_response";
    let profile = if config.profile.trim().is_empty() {
        "generic"
    } else {
        config.profile.as_str()
    };
    let failed_phase = options
        .phase_scope
        .clone()
        .or_else(|| Some("minimal-loop".to_string()));
    let failed_step = options
        .step_kind
        .map(|kind| kind.as_str().to_string())
        .or_else(|| Some("model-call".to_string()));
    let handoff = crate::planner::repair::RecoveryHandoff {
        profile: profile.to_string(),
        original_goal: user_prompt.to_string(),
        failed_phase,
        failed_step,
        failure_kind: failure_kind.to_string(),
        failure_evidence: vec![
            "model_empty_response: assistant returned empty responses after two nudges and one fresh-session retry".to_string(),
            format!("empty_response_count: {empty_response_count}"),
        ],
        missing_paths: Vec::new(),
        missing_capabilities: Vec::new(),
        verify_commands: Vec::new(),
        changed_paths: changed_paths.to_vec(),
        repair_targets: vec!["resume_step_with_tool_calls".to_string()],
    };
    let prompt_path = match crate::planner::repair::save_ultra_recovery_prompt(
        &config.workspace_root,
        "model-empty-response",
        &handoff,
    ) {
        Ok(path) => path,
        Err(err) => {
            eval_events::emit(
                config.eval_events_path.as_deref(),
                json!({
                    "event": "recovery_prompt_save_failed",
                    "recovery_handoff_kind": failure_kind,
                    "reason": eval_events::body_snippet(&err.to_string()),
                    "status": "incomplete",
                }),
            );
            return None;
        }
    };
    let yaml_path = match crate::planner::repair::save_recovery_ultra_plan(
        &config.workspace_root,
        "model-empty-response",
        &handoff,
    ) {
        Ok(path) => path,
        Err(err) => {
            let prompt_display =
                crate::planner::repair::workspace_relative_handoff_path(&prompt_path);
            eval_events::emit(
                config.eval_events_path.as_deref(),
                json!({
                    "event": "recovery_ultra_plan_save_failed",
                    "recovery_handoff_kind": failure_kind,
                    "recovery_prompt_path": prompt_display,
                    "reason": eval_events::body_snippet(&err.to_string()),
                    "recovery_yaml_missing": true,
                    "status": "incomplete",
                }),
            );
            return None;
        }
    };
    let suggested_prompt_command =
        crate::planner::repair::suggested_ultra_recovery_command(&prompt_path, profile);
    let suggested_yaml_command =
        crate::planner::repair::suggested_recovery_ultra_plan_command(&yaml_path);
    let prompt_display = crate::planner::repair::workspace_relative_handoff_path(&prompt_path);
    let yaml_display = crate::planner::repair::workspace_relative_handoff_path(&yaml_path);
    eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "recovery_prompt_saved",
            "recovery_handoff_kind": failure_kind,
            "recovery_prompt_path": &prompt_display,
            "recovery_ultra_plan_path": &yaml_display,
            "recovery_yaml_missing": false,
            "recovery_yaml_roundtrip_ok": true,
            "suggested_recovery_command": suggested_prompt_command,
            "suggested_recovery_yaml_command": suggested_yaml_command,
            "recovery_profile": profile,
            "local_repair_exhausted": true,
            "failure_kind": failure_kind,
            "status": "incomplete",
        }),
    );
    Some(MinimalRecoveryPaths {
        prompt_path: prompt_display,
        yaml_path: yaml_display,
        suggested_prompt_command,
        suggested_yaml_command,
    })
}

#[derive(Debug, Clone)]
struct MinimalRecoveryPaths {
    prompt_path: String,
    yaml_path: String,
    suggested_prompt_command: String,
    suggested_yaml_command: String,
}

fn render_minimal_recovery_stop_reason(
    free_text: impl Into<String>,
    recovery_paths: Option<&MinimalRecoveryPaths>,
) -> String {
    let mut parts = eval_events::StopReasonParts::free_text(free_text);
    if let Some(paths) = recovery_paths {
        parts
            .paths
            .push(format!("recovery prompt saved: {}", paths.prompt_path));
        parts
            .paths
            .push(format!("recovery YAML saved: {}", paths.yaml_path));
        parts.commands.push(format!(
            "suggested command: {}",
            paths.suggested_prompt_command
        ));
        parts.commands.push(format!(
            "suggested YAML command: {}",
            paths.suggested_yaml_command
        ));
    }
    eval_events::render_stop_reason(&parts)
}

#[allow(clippy::too_many_arguments, reason = "handoff fields from loop")]
fn save_minimal_recovery_handoff(
    root: &Path,
    eval_events_path: Option<&Path>,
    contract: &CompletionContract,
    goal: &str,
    failure_kind: &str,
    primary_reason: &str,
    report: &crate::planner::verify::VerificationReport,
    changed_paths: &[String],
    repair_target: RepairTarget,
) -> Option<MinimalRecoveryPaths> {
    let profile = contract
        .profile
        .clone()
        .unwrap_or_else(|| "generic".to_string());
    let original_goal = contract
        .goal
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| goal.to_string());
    let failure_evidence = std::iter::once(primary_reason.to_string())
        .chain(report.dependency_missing.iter().cloned())
        .chain(
            report
                .command_failures
                .iter()
                .map(|failure| format!("{}: {}", failure.command, failure.reason)),
        )
        .chain(
            report
                .verifier_command_false_negatives
                .iter()
                .map(|failure| {
                    format!(
                        "deterministic_verify_command_bug: {}: {}",
                        failure.command, failure.reason
                    )
                }),
        )
        .chain(
            report
                .compile_errors
                .iter()
                .map(|error| format!("implementation_compile_error: {}", error.summary())),
        )
        .chain(report.profile_failures.iter().cloned())
        .collect::<Vec<_>>();
    let handoff = crate::planner::repair::RecoveryHandoff {
        profile: profile.clone(),
        original_goal,
        failed_phase: Some("minimal-loop".to_string()),
        failed_step: Some("completion-verify".to_string()),
        failure_kind: failure_kind.to_string(),
        failure_evidence,
        missing_paths: report.missing_paths.clone(),
        missing_capabilities: contract.required_capabilities.clone(),
        verify_commands: contract.verify_commands.clone(),
        changed_paths: changed_paths.to_vec(),
        repair_targets: vec![repair_target.as_str().to_string()],
    };
    let prompt_path =
        match crate::planner::repair::save_ultra_recovery_prompt(root, "minimal-loop", &handoff) {
            Ok(path) => path,
            Err(err) => {
                eval_events::emit(
                    eval_events_path,
                    json!({
                        "event": "recovery_prompt_save_failed",
                        "recovery_handoff_kind": failure_kind,
                        "reason": eval_events::body_snippet(&err.to_string()),
                        "status": "incomplete",
                    }),
                );
                return None;
            }
        };
    let yaml_path =
        match crate::planner::repair::save_recovery_ultra_plan(root, "minimal-loop", &handoff) {
            Ok(path) => path,
            Err(err) => {
                let prompt_display =
                    crate::planner::repair::workspace_relative_handoff_path(&prompt_path);
                eval_events::emit(
                    eval_events_path,
                    json!({
                        "event": "recovery_ultra_plan_save_failed",
                        "recovery_handoff_kind": failure_kind,
                        "recovery_prompt_path": prompt_display,
                        "reason": eval_events::body_snippet(&err.to_string()),
                        "recovery_yaml_missing": true,
                        "status": "incomplete",
                    }),
                );
                return None;
            }
        };
    let suggested_prompt_command =
        crate::planner::repair::suggested_ultra_recovery_command(&prompt_path, &profile);
    let suggested_yaml_command =
        crate::planner::repair::suggested_recovery_ultra_plan_command(&yaml_path);
    let prompt_display = crate::planner::repair::workspace_relative_handoff_path(&prompt_path);
    let yaml_display = crate::planner::repair::workspace_relative_handoff_path(&yaml_path);
    eval_events::emit(
        eval_events_path,
        json!({
            "event": "recovery_prompt_saved",
            "recovery_handoff_kind": failure_kind,
            "recovery_prompt_path": &prompt_display,
            "recovery_ultra_plan_path": &yaml_display,
            "recovery_yaml_missing": false,
            "recovery_yaml_roundtrip_ok": true,
            "suggested_recovery_command": suggested_prompt_command,
            "suggested_recovery_yaml_command": suggested_yaml_command,
            "recovery_profile": profile,
            "local_repair_exhausted": true,
            "failure_kind": failure_kind,
            "status": "incomplete",
        }),
    );
    Some(MinimalRecoveryPaths {
        prompt_path: prompt_display,
        yaml_path: yaml_display,
        suggested_prompt_command,
        suggested_yaml_command,
    })
}

fn dependency_setup_status(lifecycles: &[BuildVerifierLifecycleObservation]) -> &'static str {
    if lifecycles.is_empty() {
        return "not_required";
    }
    if lifecycles
        .iter()
        .any(|lifecycle| lifecycle.setup_status() == "passed")
    {
        return "ready";
    }
    if lifecycles
        .iter()
        .any(|lifecycle| matches!(lifecycle.setup_status(), "failed" | "timed_out"))
    {
        return "failed";
    }
    if lifecycles
        .iter()
        .any(|lifecycle| lifecycle.setup_status() == "blocked")
    {
        return "blocked";
    }
    if lifecycles
        .iter()
        .any(|lifecycle| lifecycle.final_status == BuildVerifierStatus::DependencyMissing)
    {
        return "missing";
    }
    if lifecycles
        .iter()
        .any(|lifecycle| lifecycle.final_status == BuildVerifierStatus::PolicyRejected)
    {
        return "policy_rejected";
    }
    if lifecycles
        .iter()
        .all(|lifecycle| lifecycle.final_status == BuildVerifierStatus::Passed)
    {
        return "ready";
    }
    "blocked"
}

fn handle_verify_repair_no_edit(
    root: &Path,
    eval_events_path: Option<&Path>,
    contract: &CompletionContract,
    goal: &str,
    state: &mut VerifyRepairState,
    changed_paths: &[String],
    options: &RunSessionOptions,
) -> anyhow::Result<VerifyRepairNoEditOutcome> {
    let Some(signature) = state.pending_signature.as_ref() else {
        return Ok(VerifyRepairNoEditOutcome::NoPendingFailure);
    };
    state.no_edit_turns += 1;
    eval_events::emit(
        eval_events_path,
        json!({
            "event": "verify_repair_turn",
            "has_edit": false,
            "inspect_only": state.no_edit_turns == 1,
            "failure_signature": signature.label(),
            "repair_target": state.pending_target.map(RepairTarget::as_str).unwrap_or(""),
            "no_edit_turns": state.no_edit_turns,
        }),
    );
    if state.no_edit_turns >= VERIFY_REPAIR_NO_EDIT_LIMIT {
        let repair_target = state.pending_target.unwrap_or(RepairTarget::Unknown);
        let report = crate::planner::verify::VerificationReport::profile_failed(format!(
            "verify_repair_no_change: no file changes after verifier failure {}",
            signature.label()
        ));
        if options.contract_enforcement == ContractEnforcement::Observe {
            let observation = ContractObservation {
                missing_paths: Vec::new(),
                missing_capabilities: state.pending_error_context.missing_capabilities.clone(),
                missing_evidence: state.pending_error_context.missing_evidence.clone(),
                missing_obligations: state.pending_error_context.missing_obligations.clone(),
                primary_reason: report.primary_reason(),
            };
            emit_contract_observation_incomplete(
                eval_events_path,
                options,
                contract,
                &observation,
                state.no_edit_turns,
                "verify_repair_no_change_observed",
                &[],
            );
            eval_events::emit(
                eval_events_path,
                json!({
                    "event": "loop_stop",
                    "reason": "verify_repair_no_change_observed",
                    "failure_signature": signature.label(),
                    "contract_enforcement": options.contract_enforcement_label(),
                    "session_scope": options.scope.as_str(),
                    "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
                    "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
                    "repair_target": state.pending_target.map(RepairTarget::as_str).unwrap_or(""),
                    "repair_target_followed": false,
                    "target_relation": "no_change",
                    "repair_follow_through": "no_change",
                    "changed_paths_before": state.changed_paths_at_failure.clone(),
                    "changed_paths_after": changed_paths,
                    "repair_turn_changed_paths": Vec::<String>::new(),
                    "missing_capabilities": observation.missing_capabilities.clone(),
                    "missing_evidence": observation.missing_evidence.clone(),
                    "missing_obligations": observation.missing_obligations.clone(),
                    "recovery_prompt_path": "",
                    "recovery_ultra_plan_path": "",
                    "recovery_yaml_missing": true,
                    "no_edit_turns": state.no_edit_turns,
                }),
            );
            return Ok(VerifyRepairNoEditOutcome::ObservationIncomplete(
                observation,
            ));
        }
        let recovery_paths = save_minimal_recovery_handoff(
            root,
            eval_events_path,
            contract,
            goal,
            "verify_repair_no_change",
            &report.primary_reason(),
            &report,
            changed_paths,
            repair_target,
        );
        eval_events::emit(
            eval_events_path,
            json!({
                "event": "loop_stop",
                "reason": "verify_repair_no_change",
                "failure_signature": signature.label(),
                "repair_target": state.pending_target.map(RepairTarget::as_str).unwrap_or(""),
                "repair_target_followed": false,
                "target_relation": "no_change",
                "repair_follow_through": "no_change",
                "changed_paths_before": state.changed_paths_at_failure.clone(),
                "changed_paths_after": changed_paths,
                "repair_turn_changed_paths": Vec::<String>::new(),
                "recovery_prompt_path": recovery_paths
                    .as_ref()
                    .map(|paths| paths.prompt_path.clone())
                    .unwrap_or_default(),
                "recovery_ultra_plan_path": recovery_paths
                    .as_ref()
                    .map(|paths| paths.yaml_path.clone())
                    .unwrap_or_default(),
                "recovery_yaml_missing": recovery_paths.is_none(),
                "no_edit_turns": state.no_edit_turns,
            }),
        );
        let mut error_context = state.pending_error_context.clone();
        if error_context.is_empty() {
            error_context = RunSessionErrorContext::from_repair_target(repair_target);
        } else if error_context.repair_target.is_none() {
            error_context.repair_target = Some(repair_target.as_str().to_string());
        }
        return Err(RunSessionError::new(
            render_minimal_recovery_stop_reason(
                "completion contract verify repair made no file changes",
                recovery_paths.as_ref(),
            ),
            error_context,
        )
        .into());
    }
    Ok(VerifyRepairNoEditOutcome::Feedback(
        super::feedback::verify_repair_edit_required(
            &signature.label(),
            state.no_edit_turns,
            VERIFY_REPAIR_NO_EDIT_LIMIT,
        ),
    ))
}

fn reanchored_verify_feedback_if_needed(
    feedback: String,
    root: &std::path::Path,
    repair_follow_through: Option<RepairFollowThrough>,
    repair_target: RepairTarget,
    report: &crate::planner::verify::VerificationReport,
    contract: &CompletionContract,
    runtime_acceptance: &RuntimeAcceptanceReport,
) -> String {
    if !matches!(
        repair_follow_through,
        Some(RepairFollowThrough::TargetNotFollowed | RepairFollowThrough::UnrelatedChange)
    ) {
        return feedback;
    }
    let paths =
        follow_through_anchor_paths(root, repair_target, report, contract, runtime_acceptance);
    format!(
        "Previous edit did not address the failure. You must edit one of the following files: {}\n\n{}",
        paths.join(", "),
        feedback
    )
}

fn follow_through_anchor_paths(
    root: &std::path::Path,
    repair_target: RepairTarget,
    report: &crate::planner::verify::VerificationReport,
    contract: &CompletionContract,
    runtime_acceptance: &RuntimeAcceptanceReport,
) -> Vec<String> {
    if !report.compile_errors.is_empty() {
        return report
            .compile_errors
            .iter()
            .filter(|error| {
                !crate::minimal_loop::compile_repair_scope::is_foreign(Some(root), error)
            })
            .map(|error| error.path.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
    }
    let mut paths = Vec::new();
    for target in &runtime_acceptance.obligation_repair_targets {
        if target.target_role == "implementation" && !target.target_path.trim().is_empty() {
            push_unique(&mut paths, target.target_path.clone());
        }
    }
    if !paths.is_empty() {
        return paths;
    }
    if contract
        .required_obligations
        .iter()
        .any(|role| role == "implementation")
    {
        for path in target_implementation_files(report, Some(contract)) {
            push_unique(&mut paths, path);
        }
    }
    if !paths.is_empty() {
        return paths;
    }
    if matches!(
        repair_target,
        RepairTarget::CapabilityMissing | RepairTarget::EmptyApp | RepairTarget::Implementation
    ) {
        for path in target_implementation_files(report, Some(contract)) {
            push_unique(&mut paths, path);
        }
    }
    if !paths.is_empty() {
        return paths;
    }
    for path in target_implementation_files(report, Some(contract)) {
        push_unique(&mut paths, path);
    }
    if paths.is_empty() {
        paths.push("src/app/page.tsx".to_string());
    }
    paths
}

fn push_unique(out: &mut Vec<String>, value: String) {
    if !out.contains(&value) {
        out.push(value);
    }
}

fn terminal_verify_stop_reason(
    report: &crate::planner::verify::VerificationReport,
    signature: &VerificationSignature,
    previous_signature: Option<&VerificationSignature>,
    verdict: RepairProgressVerdict,
    repair_target: RepairTarget,
) -> String {
    if !report.compile_errors.is_empty() {
        return "implementation_compile_error".to_string();
    }
    if !report.verifier_command_false_negatives.is_empty() {
        return "deterministic_verify_command_bug".to_string();
    }
    if !report.dependency_missing.is_empty() {
        return "dependency_setup_missing".to_string();
    }
    if report.command_failures.iter().any(|failure| {
        failure.reason.contains("build_verify_policy_rejected")
            || failure.reason.contains("verify command may not")
    }) {
        return "verify_command_policy_error".to_string();
    }
    if report.command_failures.iter().any(|failure| {
        failure.reason.contains("build_verify_failed")
            || failure.command.contains("npm run build")
            || failure.command.contains("next build")
    }) {
        return "build_verify_failed".to_string();
    }
    if report
        .profile_failures
        .iter()
        .any(|reason| reason.contains("build_verify_blocked"))
    {
        return "build_verify_blocked".to_string();
    }
    if report
        .profile_failures
        .iter()
        .any(|reason| reason.contains("missing_required_capabilities"))
    {
        return "missing_required_capabilities".to_string();
    }
    if report
        .profile_failures
        .iter()
        .any(|reason| reason.contains("missing_required_evidence"))
    {
        return "missing_required_evidence".to_string();
    }
    if report
        .profile_failures
        .iter()
        .any(|reason| reason.contains("weak_verification_evidence"))
    {
        return "weak_verification_evidence".to_string();
    }
    if report
        .profile_failures
        .iter()
        .any(|reason| reason.contains("tailwind_contract_failure"))
    {
        return "tailwind_contract_failure".to_string();
    }
    if report
        .profile_failures
        .iter()
        .any(|reason| !reason.contains("deferred verify requirement pending"))
    {
        return "profile_contract_failure".to_string();
    }
    if report
        .profile_failures
        .iter()
        .any(|reason| reason.contains("deferred verify requirement pending"))
    {
        return "deferred_verify_requirement_pending".to_string();
    }
    if signature.has_test_discovery_failure() {
        return "test_discovery_failure".to_string();
    }
    if signature.has_test_framework_mismatch() {
        return "test_framework_mismatch".to_string();
    }
    if previous_signature.is_some() {
        match verdict {
            RepairProgressVerdict::Unchanged
            | RepairProgressVerdict::Regressed
            | RepairProgressVerdict::Invalid => {
                if repair_target == RepairTarget::DependencySetup {
                    return "dependency_setup_blocked".to_string();
                }
                return format!("verify_repair_progress_{}", verdict.as_str());
            }
            RepairProgressVerdict::Passed | RepairProgressVerdict::Improved => {}
        }
    }
    "verify_repair_exhausted".to_string()
}

fn should_emit_artifact_recovery(
    enabled: bool,
    non_edit_streak: usize,
    missing_paths: &[String],
    contract: Option<&CompletionContract>,
    root: &Path,
) -> bool {
    enabled
        && !missing_paths.is_empty()
        && non_edit_streak >= ARTIFACT_NON_EDIT_STAGNATION_THRESHOLD
        && !contract.is_some_and(|contract| contract.dependency_precondition_active(root))
}

fn implement_step(options: &RunSessionOptions) -> bool {
    options.step_kind == Some(RunSessionStepKind::Implement)
}

fn read_only_objective_excerpt(user_prompt: &str) -> String {
    eval_events::body_snippet(user_prompt)
}

struct ArtifactRecoveryFeedbackContext<'a> {
    eval_events_path: Option<&'a Path>,
    enabled: bool,
    missing_paths: &'a [String],
    required_paths: &'a [String],
    contract: Option<&'a CompletionContract>,
    root: &'a Path,
}

fn maybe_artifact_recovery_feedback(
    state: &mut ArtifactRecoveryState,
    non_edit_streak: &mut usize,
    context: ArtifactRecoveryFeedbackContext<'_>,
) -> anyhow::Result<Option<String>> {
    if !should_emit_artifact_recovery(
        context.enabled,
        *non_edit_streak,
        context.missing_paths,
        context.contract,
        context.root,
    ) {
        return Ok(None);
    }
    let target_path = state
        .sync_target(context.required_paths, context.missing_paths)
        .unwrap_or_default();
    state.target_attempts += 1;
    if state.target_attempts > ARTIFACT_RECOVERY_ATTEMPT_LIMIT {
        eval_events::emit(
            context.eval_events_path,
            json!({
                "event": "loop_stop",
                "reason": "artifact_recovery_exhausted",
                "missing_paths": context.missing_paths,
                "non_edit_streak": *non_edit_streak,
                "attempts": state.target_attempts - 1,
                "last_target_path": target_path,
                "last_model_action": state.last_model_action,
            }),
        );
        bail!("artifact recovery exhausted");
    }
    eval_events::emit(
        context.eval_events_path,
        json!({
            "event": "artifact_stagnation_feedback",
            "missing_paths": context.missing_paths,
            "attempt": state.target_attempts,
            "attempt_limit": ARTIFACT_RECOVERY_ATTEMPT_LIMIT,
            "non_edit_streak": *non_edit_streak,
            "target_path": target_path,
            "target_attempt": state.target_attempts,
            "last_model_action": state.last_model_action,
        }),
    );
    *non_edit_streak = 0;
    Ok(Some(super::feedback::artifact_stagnation_for_target(
        context.missing_paths,
        &target_path,
        state.target_attempts,
        ARTIFACT_RECOVERY_ATTEMPT_LIMIT,
    )))
}

fn provider_error_allows_xml_fallback(err: &anyhow::Error) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    if crate::providers::streaming::is_after_first_chunk_error(&lower) {
        return false;
    }
    if lower.contains(" api failed:")
        || lower.contains("http")
        || lower.contains("status")
        || lower.contains("network")
        || lower.contains("timeout")
    {
        return false;
    }
    lower.contains("function_call")
        || lower.contains("tool call")
        || lower.contains("tool_call")
        || lower.contains("provider parse")
        || lower.contains("parse")
}

fn provider_error_allows_native_tool_retry(err: &anyhow::Error) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    if crate::providers::streaming::is_after_first_chunk_error(&lower) {
        return false;
    }
    if lower.contains(" api failed:")
        || lower.contains("http")
        || lower.contains("status")
        || lower.contains("network")
        || lower.contains("timeout")
    {
        return false;
    }
    lower.contains("function_call")
        || lower.contains("tool call")
        || lower.contains("tool_call")
        || lower.contains("provider parse")
}

fn looks_like_progress_without_tool(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    lower.contains("i will")
        || lower.contains("next")
        || lower.contains("作成します")
        || lower.contains("実装します")
        || lower.contains("進めます")
}
fn changed_path_from_call(root: &Path, arguments: &serde_json::Value) -> Option<String> {
    if crate::tools::workspace_scope::is_container() {
        return crate::tools::workspace_scope::paths::container_changed_path(root, arguments);
    }
    let normalized = normalized_tool_path_arg(root, arguments)?;
    let path = resolve_existing(root, &normalized).ok()?;
    let root = root.canonicalize().ok()?;
    Some(crate::tools::path_guard::relative_display(&root, &path))
}

fn normalized_tool_path_arg(root: &Path, arguments: &serde_json::Value) -> Option<String> {
    let raw = arguments.get("path")?.as_str()?;
    match normalize_workspace_path(root, raw).ok()? {
        Some(normalization) => Some(normalization.relative),
        None => Some(raw.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::short_circuit::{ShortCircuitContext, maybe_short_circuit_satisfied_step};
    use super::*;
    use crate::minimal_loop::repair_target::classify_repair_target;
    use crate::planner::verify::VerificationReport;
    use crate::providers::AssistantReply;
    use crate::state::ToolCall;
    use serde_json::json;
    use std::sync::{Arc, Mutex, MutexGuard};

    #[derive(Clone)]
    struct Fake {
        replies: Arc<Mutex<Vec<anyhow::Result<AssistantReply>>>>,
    }

    impl Fake {
        fn new(replies: Vec<anyhow::Result<AssistantReply>>) -> Self {
            Self {
                replies: Arc::new(Mutex::new(replies)),
            }
        }

        fn remaining_replies(&self) -> usize {
            self.replies.lock().unwrap().len()
        }
    }

    impl ChatClient for Fake {
        fn label(&self) -> &str {
            "fake"
        }
        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }
        fn supports_native_tools(&self, _model: &str) -> bool {
            true
        }
        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[crate::tools::registry::ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.replies.lock().unwrap().remove(0)
        }
    }

    #[derive(Clone)]
    struct DelayedFake {
        replies: Arc<Mutex<Vec<DelayedReply>>>,
    }

    type DelayedReply = (Duration, anyhow::Result<AssistantReply>);

    impl DelayedFake {
        fn new(replies: Vec<DelayedReply>) -> Self {
            Self {
                replies: Arc::new(Mutex::new(replies)),
            }
        }
    }

    impl ChatClient for DelayedFake {
        fn label(&self) -> &str {
            "delayed-fake"
        }
        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }
        fn supports_native_tools(&self, _model: &str) -> bool {
            true
        }
        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[crate::tools::registry::ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            let (delay, reply) = self.replies.lock().unwrap().remove(0);
            std::thread::sleep(delay);
            reply
        }
    }

    #[derive(Clone)]
    struct RecordingFake {
        replies: Arc<Mutex<Vec<anyhow::Result<AssistantReply>>>>,
        requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
    }

    impl RecordingFake {
        fn new(replies: Vec<anyhow::Result<AssistantReply>>) -> Self {
            Self {
                replies: Arc::new(Mutex::new(replies)),
                requests: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn requests(&self) -> MutexGuard<'_, Vec<Vec<ConversationMessage>>> {
            self.requests.lock().unwrap()
        }
    }

    impl ChatClient for RecordingFake {
        fn label(&self) -> &str {
            "recording-fake"
        }
        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }
        fn supports_native_tools(&self, _model: &str) -> bool {
            true
        }
        fn chat(
            &mut self,
            _model: &str,
            messages: &[ConversationMessage],
            _tools: &[crate::tools::registry::ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.requests.lock().unwrap().push(messages.to_vec());
            self.replies.lock().unwrap().remove(0)
        }
    }

    fn empty_reply() -> AssistantReply {
        AssistantReply {
            content: String::new(),
            tool_calls: Vec::new(),
            prompt_tokens: None,
            completion_tokens: None,
        }
    }

    fn read_reply(path: &str) -> AssistantReply {
        AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new("Read", json!({"path": path}))],
            prompt_tokens: None,
            completion_tokens: None,
        }
    }

    fn config(root: std::path::PathBuf) -> Config {
        Config {
            workspace_root: root,
            state_dir: std::path::PathBuf::from("state"),
            yes: true,
            offline: false,
            context_budget: 1000,
            model: "m".to_string(),
            provider: crate::config::Provider::Ollama,
            tool_protocol: None,
            openai_api: crate::config::OpenAiApi::ChatCompletions,
            prompt_layout: crate::config::PromptLayout::Stable,
            plan_preset: crate::config::PlanPreset::None,
            intent_override: None,
            planner_model: "m".to_string(),
            planner_provider: crate::config::Provider::Ollama,
            planner_think: Some(crate::config::OllamaThink::False),
            classifier_model: "m".to_string(),
            classifier_provider: crate::config::Provider::Ollama,
            openai_compatible: None,
            ollama_host: "http://localhost:11434".to_string(),
            ollama_think: None,
            lm_studio_host: "http://localhost:1234".to_string(),
            num_predict: 100,
            max_iterations: 4,
            recovery_plan_auto_runs: 0,
            chat_timeout_secs: 1,
            chat_timeout_source: "override:test".to_string(),
            field_sources: crate::config::ConfigFieldSources::default(),
            chat_retries: 1,
            stream: false,
            eval_events_path: None,
            completion_contract_path: None,
            resume: None,
            fresh_session: false,
            no_footer: false,
            narration: crate::config::NarrationMode::Normal,
            profile: "generic".to_string(),
            profile_explicit: false,
            profile_inference: None,
            style: "default".to_string(),
            action: crate::config::Action::Repl,
        }
    }

    fn event_values(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect()
    }

    include!("loop_run/repair_pressure_tests.rs");
    include!("loop_run/issue420_tests.rs");
    include!("loop_run/issue440_tests.rs");
    include!("loop_run/issue1236_recoverable_path_tests.rs");
    include!("loop_run/issue1238_dangerous_command_tests.rs");
    include!("loop_run/issue1326_offline_refusal_tests.rs");

    #[test]
    fn command_timeout_repetition_uses_similarity_and_guides_strategy_change() {
        let mut state = RecoverableToolErrorState::default();
        let first = anyhow::anyhow!(
            "command_timeout: ls -R && cat package.json\nstatus: timed out\nelapsed_ms: 180001"
        );
        let second = anyhow::anyhow!(
            "command_timeout: ls -R src/app && cat package.json\nstatus: timed out\nelapsed_ms: 180013"
        );
        let third =
            anyhow::anyhow!("command_timeout: LS    -R\nstatus: timed out\nelapsed_ms: 180021");

        assert_eq!(state.record("Bash", &first), 1);
        assert_eq!(state.record("Bash", &second), 2);
        assert_eq!(state.record("Bash", &third), 3);
        assert_eq!(command_timeout_similarity_key(&first.to_string()), "ls -R");
        let feedback = command_timeout_strategy_feedback(&first.to_string(), 2);
        assert!(feedback.contains("ls -R recurses"), "{feedback}");
        assert!(feedback.contains("node_modules"), "{feedback}");
        assert!(feedback.contains("list src/"), "{feedback}");
    }

    #[test]
    fn step_wall_clock_cap_self_terminates_with_time_sink() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.md"), "facts").unwrap();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        cfg.max_iterations = 8;
        let mut fake =
            DelayedFake::new(vec![(Duration::from_millis(5), Ok(read_reply("notes.md")))]);
        let mut session = SessionSnapshot::new();
        let mut options = RunSessionOptions::plan_step(RunSessionStepKind::Implement);
        options.step_wall_clock_cap = Some(Duration::from_millis(1));

        let err = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Implement the requested helper after inspecting notes.md.",
            &[],
            &cfg,
            &NOOP_UI,
            options,
        )
        .unwrap_err()
        .to_string();

        assert!(err.contains("step_wall_clock_exhausted"), "{err}");
        assert!(err.contains("provider"), "{err}");
        let events = event_values(&events);
        let stop = events
            .iter()
            .find(|event| event.get("event").and_then(Value::as_str) == Some("loop_stop"))
            .unwrap();
        assert_eq!(
            stop.get("reason").and_then(Value::as_str),
            Some("step_wall_clock_exhausted")
        );
        assert!(
            stop.get("dominant_time_sink")
                .and_then(Value::as_str)
                .unwrap()
                .contains("provider"),
            "{stop}"
        );
    }

    #[test]
    fn fake_write_then_final() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"a.txt","content":"ok"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let result = run_session_with_required_paths(
            &mut fake,
            &mut session,
            "create a.txt",
            &["a.txt".to_string()],
            &config(dir.path().to_path_buf()),
        )
        .unwrap();
        assert_eq!(result, "done");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "ok"
        );
    }

    #[test]
    fn repeated_empty_responses_stop_as_model_empty_response_with_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        cfg.max_iterations = 1;
        let mut fake = Fake::new(vec![
            Ok(empty_reply()),
            Ok(empty_reply()),
            Ok(empty_reply()),
            Ok(empty_reply()),
        ]);
        let mut session = SessionSnapshot::new();
        let err = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "Create the content editor setup artifacts.",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("model_empty_response"), "{err}");
        assert!(err.contains("recovery prompt saved:"), "{err}");
        let events = event_values(&events);
        let stages = events
            .iter()
            .filter(|event| {
                event.get("event").and_then(Value::as_str) == Some("empty_response_escalation")
            })
            .map(|event| {
                event
                    .get("stage")
                    .and_then(Value::as_str)
                    .unwrap()
                    .to_string()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            stages,
            vec![
                "nudge_1",
                "nudge_2",
                "fresh_session_retry_scheduled",
                "fresh_session_retry"
            ]
        );
        let stop = events
            .iter()
            .find(|event| event.get("event").and_then(Value::as_str) == Some("loop_stop"))
            .unwrap();
        assert_eq!(
            stop.get("reason").and_then(Value::as_str),
            Some("model_empty_response")
        );
        let recovery = events
            .iter()
            .find(|event| {
                event.get("event").and_then(Value::as_str) == Some("recovery_prompt_saved")
            })
            .unwrap();
        let prompt_path = recovery
            .get("recovery_prompt_path")
            .and_then(Value::as_str)
            .unwrap();
        let prompt = std::fs::read_to_string(dir.path().join(prompt_path)).unwrap();
        assert!(prompt.contains("model_empty_response"), "{prompt}");
    }

    #[test]
    fn provider_turn_timeout_retries_once_then_stops_with_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        cfg.chat_timeout_secs = 0;
        let mut fake = DelayedFake::new(vec![
            (
                Duration::from_millis(1),
                Ok(AssistantReply::text("discarded first reply")),
            ),
            (
                Duration::from_millis(1),
                Ok(AssistantReply::text("discarded second reply")),
            ),
        ]);
        let mut session = SessionSnapshot::new();

        let err = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "Create a bounded provider turn artifact.",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap_err()
        .to_string();

        assert!(err.contains("provider_turn_timeout"), "{err}");
        assert!(err.contains("recovery prompt saved:"), "{err}");
        let events = event_values(&events);
        let durations = events
            .iter()
            .filter(|event| {
                event.get("event").and_then(Value::as_str) == Some("provider_turn_duration")
            })
            .collect::<Vec<_>>();
        assert_eq!(durations.len(), 2, "{events:?}");
        assert!(durations.iter().all(|event| {
            event
                .get("timed_out")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        }));
        let timeouts = events
            .iter()
            .filter(|event| {
                event.get("event").and_then(Value::as_str) == Some("provider_turn_timeout")
            })
            .collect::<Vec<_>>();
        assert_eq!(timeouts.len(), 2, "{events:?}");
        assert_eq!(
            timeouts[0].get("terminal").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            timeouts[1].get("terminal").and_then(Value::as_bool),
            Some(true)
        );
        let stop = events
            .iter()
            .find(|event| event.get("event").and_then(Value::as_str) == Some("loop_stop"))
            .unwrap();
        assert_eq!(
            stop.get("reason").and_then(Value::as_str),
            Some("provider_turn_timeout")
        );
        let recovery = events
            .iter()
            .find(|event| {
                event.get("event").and_then(Value::as_str) == Some("recovery_prompt_saved")
            })
            .unwrap();
        let prompt_path = recovery
            .get("recovery_prompt_path")
            .and_then(Value::as_str)
            .unwrap();
        let prompt = std::fs::read_to_string(dir.path().join(prompt_path)).unwrap();
        assert!(prompt.contains("provider_turn_timeout"), "{prompt}");
    }

    #[test]
    fn empty_response_recovery_at_second_nudge_continues_normally() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        cfg.max_iterations = 2;
        let mut fake = Fake::new(vec![
            Ok(empty_reply()),
            Ok(empty_reply()),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"a.txt","content":"ok"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "Create the requested file.",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        assert!(dir.path().join("a.txt").is_file());
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains("\"stage\":\"nudge_1\""));
        assert!(event_text.contains("\"stage\":\"nudge_2\""));
        assert!(event_text.contains("\"event\":\"empty_response_recovered\""));
        assert!(!event_text.contains("model_empty_response"));
    }

    #[test]
    fn empty_response_fresh_session_retry_uses_step_only_context_and_continues() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        cfg.max_iterations = 2;
        let mut fake = RecordingFake::new(vec![
            Ok(empty_reply()),
            Ok(empty_reply()),
            Ok(empty_reply()),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"a.txt","content":"ok"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "Create the requested file with a tool call.",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        let requests = fake.requests();
        assert_eq!(requests.len(), 5);
        let fresh_request = &requests[3];
        assert_eq!(
            fresh_request
                .iter()
                .filter(|message| message.role == "user"
                    && message.content == "Create the requested file with a tool call.")
                .count(),
            1
        );
        assert!(
            fresh_request
                .iter()
                .all(|message| message.role != "assistant" && message.role != "tool"),
            "{fresh_request:?}"
        );
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains("\"stage\":\"fresh_session_retry\""));
        assert!(event_text.contains("\"fresh_session_retry\":true"));
        assert!(!event_text.contains("model_empty_response"));
    }

    #[test]
    fn default_run_session_options_preserve_prompt_artifact_extraction() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(dir.path().join("events.jsonl"));
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"a.txt","content":"ok"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "Create the file.\n\nRequired final artifacts:\n- a.txt",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        assert!(dir.path().join("a.txt").is_file());
        let events = std::fs::read_to_string(dir.path().join("events.jsonl")).unwrap();
        assert!(events.contains(r#""effective_required_paths":["a.txt"]"#));
    }

    #[test]
    fn plan_step_disables_prompt_required_artifact_extraction() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![Ok(AssistantReply::text("workspace inspected"))]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Inspect workspace.\n\nRequired final artifacts:\n- README.md",
            &[],
            &config(dir.path().to_path_buf()),
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Inspect),
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        assert!(!dir.path().join("README.md").exists());
    }

    #[test]
    fn plan_step_disables_completion_contract_verification_side_effects() {
        let dir = tempfile::tempdir().unwrap();
        let contract = dir.path().join("contract.json");
        std::fs::write(&contract, "not json").unwrap();
        let mut cfg = config(dir.path().to_path_buf());
        cfg.completion_contract_path = Some(contract);
        let mut fake = Fake::new(vec![Ok(AssistantReply::text("workspace inspected"))]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Inspect workspace",
            &[],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Inspect),
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
    }

    #[test]
    fn implement_plan_step_keeps_completion_contract_authority_enabled() {
        let implement = RunSessionOptions::plan_step(RunSessionStepKind::Implement);
        assert!(implement.contract_runtime_enabled());
        assert!(implement.contract_path_merge_enabled());

        for kind in [
            RunSessionStepKind::Inspect,
            RunSessionStepKind::Setup,
            RunSessionStepKind::Verify,
            RunSessionStepKind::Report,
        ] {
            let options = RunSessionOptions::plan_step(kind);
            assert!(!options.contract_runtime_enabled(), "{kind:?}");
            assert!(!options.contract_path_merge_enabled(), "{kind:?}");
        }
    }

    #[test]
    fn plan_step_interactive_completion_requires_capability_evidence_after_path_exists() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        let static_page = "export default function Page(){ return <main><canvas /></main>; }";
        let interactive_page = r#""use client";
import { useEffect, useState } from "react";
export default function Page(){
  const [score,setScore] = useState(0);
  const [gameState,setGameState] = useState("playing");
  const enemies = [{ x: 1, y: 2 }];
  useEffect(() => {
    const onKeyDown = () => setScore((value) => value + 1);
    const frame = requestAnimationFrame(() => {
      const collision = enemies.some((enemy) => enemy.x > 0);
      if (collision) {
        setScore((value) => value + 10);
        setGameState("gameover");
      }
    });
    window.addEventListener("keydown", onKeyDown);
    return () => {
      cancelAnimationFrame(frame);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, []);
  return <main tabIndex={0} onKeyDown={() => setScore(score + 1)}><canvas /><p>enemy collision score {score} {gameState}</p></main>;
}
"#;
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"src/app/page.tsx","content":static_page}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"src/app/page.tsx","content":interactive_page}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
        ]);
        let prompt = "Execute exactly one StepPlan step.\n\nCurrent step kind:\nimplement\n\nRequired final capabilities:\n- stateful_interaction\n- player_control\n- adversary_or_challenge\n- progression_or_score\n- failure_or_collision_rule\n\nRequired final evidence:\n- implementation_artifact\n- visible_interactive_surface_evidence\n- user_input_handler_evidence\n- stateful_update_evidence\n- challenge_or_adversary_evidence\n- score_or_progression_evidence\n- failure_or_collision_evidence\n\nExpected paths after this step:\n- src/app/page.tsx";
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            prompt,
            &["src/app/page.tsx".to_string()],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Implement),
        )
        .unwrap();
        assert_eq!(
            outcome.stop_reason,
            RunStopReason::RequiredArtifactsSatisfiedAfterTool
        );
        assert_eq!(outcome.iterations, 2);
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains("\"event\":\"step_capability_evidence_check\""));
        assert!(event_text.contains("\"ok\":false"));
        assert!(event_text.contains("\"ok\":true"));
        assert!(event_text.contains("stateful_update_evidence"));
        assert!(event_text.contains("failure_or_collision_evidence"));
    }

    #[test]
    fn plan_step_non_interactive_completion_preserves_path_only_success() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![Ok(AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new(
                "Write",
                json!({"path":"a.txt","content":"ok"}),
            )],
            prompt_tokens: None,
            completion_tokens: None,
        })]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Execute one implement step.\n\nExpected paths after this step:\n- a.txt",
            &["a.txt".to_string()],
            &config(dir.path().to_path_buf()),
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Implement),
        )
        .unwrap();
        assert_eq!(
            outcome.stop_reason,
            RunStopReason::RequiredArtifactsSatisfiedAfterTool
        );
        assert_eq!(outcome.iterations, 1);
    }

    #[test]
    fn verify_step_with_bash_then_final_text_is_allowed() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Bash", json!({"command":"true"}))],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("verification passed")),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Create app. Verify the current step.",
            &[],
            &config(dir.path().to_path_buf()),
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Verify),
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        assert_eq!(outcome.tool_calls, 1);
    }

    #[test]
    fn verify_step_with_bash_only_can_delegate_to_runner() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![Ok(AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new("Bash", json!({"command":"true"}))],
            prompt_tokens: None,
            completion_tokens: None,
        })]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Create app. Verify the current step.",
            &[],
            &config(dir.path().to_path_buf()),
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Verify),
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        assert_eq!(outcome.final_text, "step tool observation completed");
        assert_eq!(outcome.tool_calls, 1);
    }

    #[test]
    fn verify_step_bash_semantic_pipe_is_policy_error_not_evidence() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("package.json"), r#"{"scripts":{}}"#).unwrap();
        let events_path = dir.path().join(".anvil/runs/test/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Bash",
                    json!({"command":"cat package.json | grep 3011"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Bash",
                    json!({"command":"test -f package.json"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Create app. Verify the current step.",
            &[],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Verify),
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        assert_eq!(outcome.final_text, "step tool observation completed");
        let events = event_values(&events_path);
        let policy_error = events
            .iter()
            .find(|event| event.get("event").and_then(Value::as_str) == Some("tool_policy_error"));
        assert_eq!(
            policy_error.and_then(|event| event.get("policy_error_kind")),
            Some(&json!("verify_command_policy_error"))
        );
        assert_eq!(
            policy_error.and_then(|event| event.get("verify_command_violation_kind")),
            Some(&json!("shell_control_syntax"))
        );
        let blocked_policy = events.iter().find(|event| {
            event.get("event").and_then(Value::as_str) == Some("runtime_bash_policy")
                && event.get("blocked").and_then(Value::as_bool) == Some(true)
        });
        assert_eq!(
            blocked_policy.and_then(|event| event.get("deterministic_verifier_evidence")),
            Some(&json!(false))
        );
        let blocked_policy = blocked_policy.unwrap();
        assert_eq!(
            blocked_policy["original_command"],
            "cat package.json | grep 3011"
        );
        assert_eq!(blocked_policy["violation_kind"], "shell_control_syntax");
        assert_eq!(blocked_policy["normalized_commands"], json!([]));
        let successful_bash_execs = events
            .iter()
            .filter(|event| {
                event.get("event").and_then(Value::as_str) == Some("tool_execute")
                    && event.get("name").and_then(Value::as_str) == Some("Bash")
                    && event.get("status").and_then(Value::as_str) == Some("ok")
            })
            .count();
        assert_eq!(successful_bash_execs, 1);
    }

    #[test]
    fn verify_step_runtime_splits_shell_control_bash_segments() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(
            dir.path().join("src/app/page.tsx"),
            "export default function Page() {}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"next build"}}"#,
        )
        .unwrap();
        let events_path = dir.path().join(".anvil/runs/test/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        let mut fake = Fake::new(vec![Ok(AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new(
                "Bash",
                json!({"command":"ls -R src/app && cat package.json"}),
            )],
            prompt_tokens: None,
            completion_tokens: None,
        })]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Create app. Verify the current step.",
            &[],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Verify),
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        let bash_result = session
            .messages
            .iter()
            .find(|message| message.role == "tool" && message.name.as_deref() == Some("Bash"))
            .map(|message| message.content.as_str())
            .unwrap_or_default();
        assert!(
            bash_result.contains("combined_outcome: Success"),
            "{bash_result}"
        );
        assert!(
            bash_result.contains("segment 1 command: ls -R src/app"),
            "{bash_result}"
        );
        assert!(
            bash_result.contains("segment 2 command: cat package.json"),
            "{bash_result}"
        );
        assert!(bash_result.contains("page.tsx"), "{bash_result}");
        assert!(bash_result.contains("next build"), "{bash_result}");
        let events = event_values(&events_path);
        assert!(
            !events.iter().any(
                |event| event.get("event").and_then(Value::as_str) == Some("tool_policy_error")
            ),
            "{events:?}"
        );
        let policy = events
            .iter()
            .find(|event| event.get("event").and_then(Value::as_str) == Some("runtime_bash_policy"))
            .unwrap();
        assert_eq!(
            policy.get("normalization_kind").and_then(Value::as_str),
            Some("shell_control_split")
        );
        assert_eq!(
            policy["original_command"],
            "ls -R src/app && cat package.json"
        );
        assert_eq!(policy["violation_kind"], "shell_control_split");
        assert_eq!(policy["normalized_commands"].as_array().unwrap().len(), 2);
        let normalization = events
            .iter()
            .find(|event| event["event"] == "verify_command_normalized_at_runtime")
            .unwrap();
        assert_eq!(normalization["normalization_kind"], "shell_control_split");
        assert_eq!(
            normalization["normalized_commands"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn verify_step_runtime_substitutes_install_segment_before_verify_segment() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"node -e \"process.exit(0)\""},"dependencies":{}}"#,
        )
        .unwrap();
        let events_path = dir.path().join(".anvil/runs/test/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        let mut fake = Fake::new(vec![Ok(AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new(
                "Bash",
                json!({"command":"npm install && test -f package.json"}),
            )],
            prompt_tokens: None,
            completion_tokens: None,
        })]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Verify the current step.",
            &[],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Verify)
                .with_dependency_setup_authority(NodeDependencySetupAuthority::PlanSetupStep),
        )
        .unwrap();

        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        let bash_result = session
            .messages
            .iter()
            .find(|message| message.role == "tool" && message.name.as_deref() == Some("Bash"))
            .map(|message| message.content.as_str())
            .unwrap_or_default();
        assert!(
            bash_result.contains("segment 1 install substituted: npm install"),
            "{bash_result}"
        );
        assert!(
            bash_result.contains("segment 2 command: test -f package.json"),
            "{bash_result}"
        );
        let events = event_values(&events_path);
        assert!(events.iter().any(|event| {
            event.get("event").and_then(Value::as_str) == Some("verify_install_substituted")
                && event.get("trigger").and_then(Value::as_str) == Some("verify_segment")
        }));
    }

    #[test]
    fn verify_step_runtime_splits_multiline_bash_segments() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(dir.path().join("src/main.py"), "print('ok')\n").unwrap();
        let events_path = dir.path().join(".anvil/runs/test/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        cfg.max_iterations = 2;
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Bash",
                    json!({"command":"test -f package.json\npython -m compileall -q src"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Verify the current step.",
            &[],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Verify),
        )
        .unwrap();

        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        let bash_result = session
            .messages
            .iter()
            .find(|message| message.role == "tool" && message.name.as_deref() == Some("Bash"))
            .map(|message| message.content.as_str())
            .unwrap_or_default();
        assert!(
            bash_result.contains("combined_outcome: Success"),
            "{bash_result}"
        );
        assert!(
            bash_result.contains("segment 2 command: python -m compileall -q src"),
            "{bash_result}"
        );
        let events = event_values(&events_path);
        let policy = events
            .iter()
            .find(|event| event.get("event").and_then(Value::as_str) == Some("runtime_bash_policy"))
            .unwrap();
        assert_eq!(
            policy.get("normalization_kind").and_then(Value::as_str),
            Some("shell_control_split")
        );
    }

    #[test]
    fn verify_step_redirect_rejection_feedback_names_write_tool_remedy() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join(".anvil/runs/test/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path);
        cfg.max_iterations = 2;
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Bash",
                    json!({"command":"cat > fixtures/input.csv\npython src/main.py fixtures/input.csv"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Verify the current step.",
            &[],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Verify),
        )
        .unwrap();

        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        let feedback = session
            .messages
            .iter()
            .find(|message| message.role == "tool" && message.name.as_deref() == Some("Bash"))
            .map(|message| message.content.as_str())
            .unwrap_or_default();
        assert!(
            feedback.contains("create files with the Write tool"),
            "{feedback}"
        );
        assert!(
            feedback.contains("keep verify to one deterministic command"),
            "{feedback}"
        );
        assert!(
            feedback.contains("python-cli behavior-probe fixture CSVs already exist"),
            "{feedback}"
        );
    }

    #[test]
    fn verify_step_runtime_preserves_and_short_circuit() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![Ok(AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new("Bash", json!({"command":"false && echo x"}))],
            prompt_tokens: None,
            completion_tokens: None,
        })]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Create app. Verify the current step.",
            &[],
            &config(dir.path().to_path_buf()),
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Verify),
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        let bash_result = session
            .messages
            .iter()
            .find(|message| message.role == "tool" && message.name.as_deref() == Some("Bash"))
            .map(|message| message.content.as_str())
            .unwrap_or_default();
        assert!(
            bash_result.contains("combined_outcome: CommandFailed"),
            "{bash_result}"
        );
        assert!(
            bash_result.contains("segment 2 skipped by && short-circuit: echo x"),
            "{bash_result}"
        );
        assert!(!bash_result.contains("stdout:\nx"), "{bash_result}");
    }

    #[test]
    fn verify_step_runtime_strips_output_truncation_pipe_before_execute() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join(".anvil/runs/test/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        let command = format!(
            "cd {} && test -f missing-marker.txt 2>&1 | tail -80",
            dir.path().display()
        );
        let mut fake = Fake::new(vec![Ok(AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new("Bash", json!({"command": command}))],
            prompt_tokens: None,
            completion_tokens: None,
        })]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Create app. Verify the current step.",
            &[],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Verify),
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        assert_eq!(outcome.final_text, "step tool observation completed");
        let bash_result = session
            .messages
            .iter()
            .find(|message| message.role == "tool" && message.name.as_deref() == Some("Bash"))
            .map(|message| message.content.as_str())
            .unwrap_or_default();
        assert!(
            bash_result.contains("outcome: CommandFailed"),
            "{bash_result}"
        );
        assert!(
            bash_result.contains("command did not succeed: test -f missing-marker.txt"),
            "{bash_result}"
        );
        assert!(!bash_result.contains("tail -80"), "{bash_result}");
        let events = event_values(&events_path);
        let policy = events
            .iter()
            .find(|event| event.get("event").and_then(Value::as_str) == Some("runtime_bash_policy"))
            .unwrap();
        assert_eq!(
            policy.get("normalization_kind").and_then(Value::as_str),
            Some("workspace_cd_normalized")
        );
        assert_eq!(policy.get("blocked").and_then(Value::as_bool), Some(false));
        let normalization = events.iter().find(|event| {
            event.get("event").and_then(Value::as_str)
                == Some("verify_command_normalized_at_runtime")
        });
        assert_eq!(
            normalization.and_then(|event| event.get("kind")),
            Some(&json!("workspace_cd_normalized"))
        );
        assert!(
            normalization
                .and_then(|event| event.get("reason"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .contains("mask the base command exit status"),
            "{events:?}"
        );
        assert!(
            normalization
                .and_then(|event| event.get("reason"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .contains("workspace cd"),
            "{events:?}"
        );
    }

    #[test]
    fn verify_step_runtime_rejects_custom_status_echo_before_safe_retry() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(
            dir.path().join("src/app/page.tsx"),
            "export default function Page() {}\n",
        )
        .unwrap();
        let events_path = dir.path().join(".anvil/runs/test/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Bash",
                    json!({"command":"test -f src/app/page.tsx && echo \"EXISTS\" || echo \"MISSING\""}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Bash",
                    json!({"command":"test -f src/app/page.tsx"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Create app. Verify the current step.",
            &[],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Verify),
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        assert_eq!(outcome.final_text, "step tool observation completed");
        let events = event_values(&events_path);
        assert!(
            events.iter().any(
                |event| event.get("event").and_then(Value::as_str) == Some("tool_policy_error")
            ),
            "{events:?}"
        );
        let policy = events
            .iter()
            .find(|event| {
                event.get("event").and_then(Value::as_str) == Some("runtime_bash_policy")
                    && event.get("blocked").and_then(Value::as_bool) == Some(true)
            })
            .unwrap();
        assert_eq!(
            policy.get("violation_kind").and_then(Value::as_str),
            Some("success_failure_echo_stripped")
        );
        assert_eq!(policy.get("blocked").and_then(Value::as_bool), Some(true));
        assert_eq!(policy.get("normalized_commands"), Some(&json!([])));
        let normalization = events.iter().find(|event| {
            event.get("event").and_then(Value::as_str)
                == Some("verify_command_normalized_at_runtime")
        });
        assert!(normalization.is_none(), "{events:?}");
    }

    #[test]
    fn verify_command_tool_boundary_inventory_routes_through_shared_normalizer() {
        let source = include_str!("loop_run.rs");
        let implementation = source.split("#[cfg(test)]").next().unwrap_or(source);
        let execute_sites = implementation
            .match_indices("registry.execute_with_cancel(")
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        assert_eq!(
            execute_sites,
            vec![
                implementation
                    .find("registry.execute_with_cancel(")
                    .unwrap()
            ],
            "new tool execution boundaries must be allowlisted and routed through runtime_bash_policy_decision"
        );
        let execute_index = execute_sites[0];
        let policy_call = implementation[..execute_index]
            .rfind("runtime_bash_policy_decision(")
            .expect("Bash policy decision before tool execution");
        let policy_impl = implementation
            .split("fn recovered_bash_command(")
            .next()
            .unwrap_or(implementation);
        policy_impl
            .find("normalize_runtime_bash_command_for_boundary(")
            .expect("runtime Bash policy routes through the shared normalizer");
        policy_impl
            .find("RuntimeBashPolicyDecision::for_step(")
            .expect("runtime Bash policy call constructs decisions through the normalized path");
        let normalized_set = implementation[policy_call..execute_index]
            .find("set_bash_command(&mut call.arguments, normalized_command)")
            .expect("normalized verifier command is written back before execution");
        implementation[policy_call..execute_index]
            .find("execute_split_runtime_bash(")
            .expect("runtime Bash shell-control split executes through bounded segments");
        let substitute_set = implementation[policy_call..execute_index]
            .find("set_bash_command(&mut call.arguments, substitute)")
            .expect("repetition substitution is written back before repeated-error bail");
        assert!(normalized_set > substitute_set || substitute_set > normalized_set);
    }

    #[test]
    fn setup_step_bash_shell_control_is_runtime_setup_not_verifier_evidence() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join(".anvil/runs/test/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        let mut fake = Fake::new(vec![Ok(AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new(
                "Bash",
                json!({"command":"printf ok && printf done"}),
            )],
            prompt_tokens: None,
            completion_tokens: None,
        })]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Set up the current step.",
            &[],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Setup),
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
        let events = event_values(&events_path);
        let policy = events.iter().find(|event| {
            event.get("event").and_then(Value::as_str) == Some("runtime_bash_policy")
        });
        assert_eq!(
            policy.and_then(|event| event.get("bash_policy_purpose")),
            Some(&json!("runtime_setup"))
        );
        assert_eq!(
            policy.and_then(|event| event.get("verifier_policy_checked")),
            Some(&json!(false))
        );
        assert_eq!(
            policy.and_then(|event| event.get("blocked")),
            Some(&json!(false))
        );
        assert_eq!(
            policy.and_then(|event| event.get("deterministic_verifier_evidence")),
            Some(&json!(false))
        );
        assert!(events.iter().any(|event| {
            event.get("event").and_then(Value::as_str) == Some("tool_execute")
                && event.get("name").and_then(Value::as_str) == Some("Bash")
                && event.get("status").and_then(Value::as_str) == Some("ok")
        }));
    }

    #[test]
    fn completion_contract_without_verify_preserves_early_success() {
        let dir = tempfile::tempdir().unwrap();
        let contract = dir.path().join("contract.json");
        std::fs::write(
            &contract,
            r#"{"required_paths":["a.txt"],"verify_commands":[]}"#,
        )
        .unwrap();
        let mut cfg = config(dir.path().to_path_buf());
        cfg.completion_contract_path = Some(contract);
        let mut fake = Fake::new(vec![Ok(AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new(
                "Write",
                json!({"path":"a.txt","content":"ok"}),
            )],
            prompt_tokens: None,
            completion_tokens: None,
        })]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "create the file",
            &[],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Implement),
        )
        .unwrap();
        assert_eq!(
            outcome.stop_reason,
            RunStopReason::RequiredArtifactsSatisfiedAfterTool
        );
    }

    #[test]
    fn minimal_loop_nextjs_required_paths_only_does_not_complete() {
        let dir = tempfile::tempdir().unwrap();
        let contract = dir.path().join("contract.json");
        std::fs::write(
            &contract,
            r#"{"required_paths":["package.json","src/app/page.tsx","src/app/layout.tsx","src/app/global.d.ts"],"verify_commands":[],"profile":"nextjs","goal":"Create a Next.js app","deferred_verify_requirements":[{"command":"npm run build","reason":"requires dependency setup","authority":"postcheck","profile":"nextjs","status":"blocked_by_dependency_setup"}],"verify_repair_cap":1}"#,
        )
        .unwrap();
        let mut cfg = config(dir.path().to_path_buf());
        cfg.completion_contract_path = Some(contract);
        let mut fake = Fake::new(vec![Ok(AssistantReply {
            content: String::new(),
            tool_calls: vec![
                ToolCall::new("Write", json!({"path":"package.json","content":"{}"})),
                ToolCall::new(
                    "Write",
                    json!({"path":"src/app/page.tsx","content":"export default function Page(){return <main/>;}\n"}),
                ),
                ToolCall::new(
                    "Write",
                    json!({"path":"src/app/layout.tsx","content":"export default function RootLayout({children}:{children:React.ReactNode}){return <html><body>{children}</body></html>}\n"}),
                ),
                ToolCall::new(
                    "Write",
                    json!({"path":"src/app/global.d.ts","content":"declare module \"*.css\";\n"}),
                ),
            ],
            prompt_tokens: None,
            completion_tokens: None,
        })]);
        let mut session = SessionSnapshot::new();
        let err = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "create a Next.js app",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("completion contract verify failed"), "{err}");
        assert!(
            err.contains("/run-ultra-plan .commandagent/plans/recovery-ultra-plan-minimal-loop-"),
            "{err}"
        );
        assert!(err.contains(".yaml"), "{err}");
        assert!(dir.path().join("package.json").is_file());
    }

    #[test]
    fn stale_absolute_path_feedback_names_root_and_model_can_adapt() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({
                        "path": "/Users/example/share/work/old-run/src/app/layout.tsx",
                        "content": "wrong"
                    }),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path": "src/app/page.tsx", "content": "ok"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
        ]);
        let mut session = SessionSnapshot::new();

        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Create the page.",
            &["src/app/page.tsx".to_string()],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Setup),
        )
        .unwrap();

        assert_eq!(
            outcome.stop_reason,
            RunStopReason::RequiredArtifactsSatisfiedAfterTool
        );
        assert_eq!(outcome.tool_calls, 2);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("src/app/page.tsx")).unwrap(),
            "ok"
        );
        assert!(session.messages.iter().any(|message| {
            message.role == "tool"
                && message.content.contains("outside the current workspace")
                && message.content.contains("src/app/page.tsx")
        }));
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains("\"method\":\"root_anchor\""));
        assert!(event_text.contains("\"method\":\"required_path\""));
        assert!(event_text.contains("\"accepted\":false"));
        assert!(event_text.contains("\"normalized\":\"src/app/page.tsx\""));
    }

    #[test]
    fn near_root_digit_variance_feedback_quotes_exact_current_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir
            .path()
            .join("localwork/commandagent_mvp/01/test0710_camp_002");
        std::fs::create_dir_all(&root).unwrap();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(root.clone());
        cfg.eval_events_path = Some(events.clone());
        let stale = dir
            .path()
            .join("localwork/commandagent_mvp/01/test0710_camp_001/src/app/page.tsx");
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path": stale.display().to_string(), "content": "wrong"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path": "src/app/page.tsx", "content": "ok"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
        ]);
        let mut session = SessionSnapshot::new();

        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Create the page.",
            &["src/app/page.tsx".to_string()],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Setup),
        )
        .unwrap();

        assert_eq!(
            outcome.stop_reason,
            RunStopReason::RequiredArtifactsSatisfiedAfterTool
        );
        assert_eq!(
            std::fs::read_to_string(root.join("src/app/page.tsx")).unwrap(),
            "ok"
        );
        let root_display = root.canonicalize().unwrap().display().to_string();
        assert!(session.messages.iter().any(|message| {
            message
                .content
                .contains("tool_args_path_near_root_corruption")
                && message.content.contains(&root_display)
                && message
                    .content
                    .contains("Do not salvage or write across workspaces")
        }));
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains("\"event\":\"tool_args_path_near_root_corruption\""));
        assert!(!event_text.contains("\"method\":\"required_path\""));
    }

    #[test]
    fn changed_path_tracking_normalizes_absolute_workspace_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        let path = dir.path().join("src/app/page.tsx");
        std::fs::write(&path, "ok").unwrap();

        let changed =
            changed_path_from_call(dir.path(), &json!({"path": path.display().to_string()}));

        assert_eq!(changed.as_deref(), Some("src/app/page.tsx"));
    }

    #[test]
    fn stale_absolute_path_fallback_uses_current_plan_artifact_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({
                        "path": "/Users/example/share/work/old-run/src/app/page.tsx",
                        "content": "page"
                    }),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path": "package.json", "content": "{}"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
        ]);
        let mut session = SessionSnapshot::new();
        let options = RunSessionOptions::plan_step(RunSessionStepKind::Setup)
            .with_path_fallback_candidates(vec!["src/app/page.tsx".to_string()]);

        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Create package and page artifacts.",
            &["package.json".to_string()],
            &cfg,
            &NOOP_UI,
            options,
        )
        .unwrap();

        assert_eq!(
            outcome.stop_reason,
            RunStopReason::RequiredArtifactsSatisfiedAfterTool
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("src/app/page.tsx")).unwrap(),
            "page"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("package.json")).unwrap(),
            "{}"
        );
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains("\"method\":\"required_path\""));
        assert!(event_text.contains("\"accepted\":true"));
        assert!(event_text.contains("\"normalized\":\"src/app/page.tsx\""));
    }

    #[test]
    fn setup_scaffold_completion_finishes_python_cli_scaffold() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.profile = "python-cli".to_string();
        cfg.eval_events_path = Some(events.clone());
        cfg.max_iterations = 1;
        let mut fake = Fake::new(vec![Ok(empty_reply()), Ok(empty_reply())]);
        let mut session = SessionSnapshot::new();

        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Scaffold the Python CLI setup files.",
            &[
                "pyproject.toml".to_string(),
                "src/csv_stats/main.py".to_string(),
            ],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Setup),
        )
        .unwrap();

        assert_eq!(
            outcome.stop_reason,
            RunStopReason::RequiredArtifactsSatisfiedAfterTool
        );
        assert!(dir.path().join("pyproject.toml").is_file());
        assert!(dir.path().join("src/csv_stats/main.py").is_file());
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains("\"event\":\"setup_scaffold_completed\""));
        assert!(event_text.contains("src/csv_stats/main.py"));
    }

    #[test]
    fn minimal_loop_repairs_after_completion_verify_failure() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let contract = dir.path().join("contract.json");
        std::fs::write(
            &contract,
            r#"{"required_paths":["a.py"],"verify_commands":["python3 -m py_compile a.py"],"verify_repair_cap":2}"#,
        )
        .unwrap();
        let mut cfg = config(dir.path().to_path_buf());
        cfg.completion_contract_path = Some(contract);
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"a.py","content":"def broken(:\n    pass\n"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"a.py","content":"def fixed():\n    return 1\n"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "create a.py",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap();
        assert_eq!(
            outcome.stop_reason,
            RunStopReason::CompletionContractSatisfied
        );
        assert_eq!(outcome.verify_attempts, 2);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.py")).unwrap(),
            "def fixed():\n    return 1\n"
        );
        assert!(!session.messages.iter().any(|message| {
            message
                .content
                .contains("Deterministic completion verification failed")
        }));
    }

    #[test]
    fn minimal_loop_stops_with_verify_repair_exhausted_after_cap() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let contract = dir.path().join("contract.json");
        std::fs::write(
            &contract,
            r#"{"required_paths":["a.py"],"verify_commands":["python3 -m py_compile a.py"],"verify_repair_cap":1}"#,
        )
        .unwrap();
        let mut cfg = config(dir.path().to_path_buf());
        cfg.completion_contract_path = Some(contract);
        let mut fake = Fake::new(vec![Ok(AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new(
                "Write",
                json!({"path":"a.py","content":"def broken(:\n    pass\n"}),
            )],
            prompt_tokens: None,
            completion_tokens: None,
        })]);
        let mut session = SessionSnapshot::new();
        let err = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "create a.py",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("completion contract verify failed"));
    }

    #[test]
    fn run_session_string_wrapper_preserves_existing_cli_behavior() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![Ok(AssistantReply::text("plain final"))]);
        let mut session = SessionSnapshot::new();
        let result = run_session(
            &mut fake,
            &mut session,
            "Summarize workspace",
            &config(dir.path().to_path_buf()),
        )
        .unwrap();
        assert_eq!(result, "plain final");
    }

    #[test]
    fn changed_paths_are_workspace_relative_after_tool_success() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![Ok(AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new(
                "Write",
                json!({"path":"src/app/page.tsx","content":"export default function Page(){return null;}"}),
            )],
            prompt_tokens: None,
            completion_tokens: None,
        })]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "create page",
            &["src/app/page.tsx".to_string()],
            &config(dir.path().to_path_buf()),
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Implement),
        )
        .unwrap();
        assert_eq!(outcome.changed_paths, vec!["src/app/page.tsx"]);
        assert_eq!(
            outcome.stop_reason,
            RunStopReason::RequiredArtifactsSatisfiedAfterTool
        );
    }

    #[test]
    fn missing_tool_argument_feedback_allows_retry() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Grep", json!({}))],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"a.txt","content":"ok"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let result = run_session_with_required_paths(
            &mut fake,
            &mut session,
            "create a.txt",
            &["a.txt".to_string()],
            &config(dir.path().to_path_buf()),
        )
        .unwrap();
        assert_eq!(result, "done");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "ok"
        );
        assert!(
            session
                .messages
                .iter()
                .any(|message| message.content.contains("recoverable validation error"))
        );
    }

    #[test]
    fn prompt_requested_artifact_feedback_then_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![
            Ok(AssistantReply::text("done")),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"a.txt","content":"ok"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("a.txt written")),
        ]);
        let mut session = SessionSnapshot::new();
        let result = run_session(
            &mut fake,
            &mut session,
            "Create the file.\n\nRequired final artifacts:\n- a.txt",
            &config(dir.path().to_path_buf()),
        )
        .unwrap();
        assert_eq!(result, "a.txt written");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "ok"
        );
        assert!(
            !session
                .messages
                .iter()
                .any(|message| message.role == "assistant" && message.content == "done")
        );
    }

    #[test]
    fn completion_without_write_feedback_then_write_then_complete() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![
            Ok(AssistantReply::text("done")),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"a.txt","content":"ok"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let result = run_session(
            &mut fake,
            &mut session,
            "create a.txt",
            &config(dir.path().to_path_buf()),
        )
        .unwrap();
        assert_eq!(result, "done");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "ok"
        );
    }

    #[test]
    fn empty_response_gets_one_retry_feedback() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![
            Ok(AssistantReply::text("")),
            Ok(AssistantReply::text("final")),
        ]);
        let mut session = SessionSnapshot::new();
        let result = run_session(
            &mut fake,
            &mut session,
            "Summarize this workspace.",
            &config(dir.path().to_path_buf()),
        )
        .unwrap();
        assert_eq!(result, "final");
        assert!(
            !session
                .messages
                .iter()
                .any(|message| message.role == "assistant" && message.content.is_empty())
        );
    }

    #[test]
    fn repeated_planned_action_without_tool_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![
            Ok(AssistantReply::text("I will create it.")),
            Ok(AssistantReply::text("I will create it now.")),
        ]);
        let mut session = SessionSnapshot::new();
        let err = run_session(
            &mut fake,
            &mut session,
            "create a.txt",
            &config(dir.path().to_path_buf()),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("missing tool call for action prompt"));
    }

    #[test]
    fn provider_http_error_does_not_enable_xml_fallback() {
        assert!(!provider_error_allows_xml_fallback(&anyhow::anyhow!(
            "OpenAI Responses API failed: 500 Internal Server Error"
        )));
        assert!(provider_error_allows_xml_fallback(&anyhow::anyhow!(
            "OpenAI function_call arguments are not valid JSON"
        )));
    }

    #[derive(Clone)]
    struct ParseRetryFake {
        replies: Arc<Mutex<Vec<anyhow::Result<AssistantReply>>>>,
        native_flags: Arc<Mutex<Vec<bool>>>,
    }

    impl ParseRetryFake {
        fn new(replies: Vec<anyhow::Result<AssistantReply>>) -> Self {
            Self {
                replies: Arc::new(Mutex::new(replies)),
                native_flags: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn native_flags(&self) -> Vec<bool> {
            self.native_flags.lock().unwrap().clone()
        }
    }

    impl ChatClient for ParseRetryFake {
        fn label(&self) -> &str {
            "parse-retry-fake"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn supports_native_tools(&self, _model: &str) -> bool {
            true
        }

        fn allows_xml_fallback(&self) -> bool {
            true
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[crate::tools::registry::ToolSpec],
            native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.native_flags.lock().unwrap().push(native_tools_enabled);
            self.replies.lock().unwrap().remove(0)
        }
    }

    #[test]
    fn malformed_native_tool_call_retries_with_native_tools_before_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = ParseRetryFake::new(vec![
            Err(anyhow::anyhow!(
                "OpenAI function_call arguments are not valid JSON"
            )),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"a.txt","content":"ok"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let result = run_session_with_required_paths(
            &mut fake,
            &mut session,
            "create a.txt",
            &["a.txt".to_string()],
            &config(dir.path().to_path_buf()),
        )
        .unwrap();

        assert_eq!(result, "done");
        assert_eq!(fake.native_flags(), vec![true, true, true]);
        assert!(!session.native_tools_disabled);
    }

    #[test]
    fn repeated_malformed_native_tool_call_eventually_uses_xml_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = ParseRetryFake::new(vec![
            Err(anyhow::anyhow!(
                "OpenAI function_call arguments are not valid JSON"
            )),
            Err(anyhow::anyhow!(
                "OpenAI function_call arguments are not valid JSON"
            )),
            Err(anyhow::anyhow!(
                "OpenAI function_call arguments are not valid JSON"
            )),
            Ok(AssistantReply::text("final")),
        ]);
        let mut session = SessionSnapshot::new();
        let result = run_session(
            &mut fake,
            &mut session,
            "Summarize this workspace.",
            &config(dir.path().to_path_buf()),
        )
        .unwrap();

        assert_eq!(result, "final");
        assert_eq!(fake.native_flags(), vec![true, true, true, false]);
        assert!(session.native_tools_disabled);
    }

    #[test]
    fn missing_relative_import_gets_repair_prompt_before_final() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"src/page.tsx","content":"import Widget from './Widget';\nexport default function Page(){return <Widget/>;}"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"src/Widget.tsx","content":"export default function Widget(){return <div/>;}"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let result = run_session(
            &mut fake,
            &mut session,
            "create a small Next.js page",
            &config(dir.path().to_path_buf()),
        )
        .unwrap();
        assert_eq!(result, "done");
        assert!(dir.path().join("src/Widget.tsx").is_file());
        assert_eq!(
            session
                .messages
                .iter()
                .filter(|message| message.role == "assistant" && message.content == "done")
                .count(),
            1
        );
    }

    #[test]
    fn required_artifact_success_waits_for_missing_relative_imports() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"src/app/page.tsx","content":"import './layout.css';\nexport default function Page(){return <main/>;}"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"src/app/layout.css","content":"main { color: white; }\n"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "create a page",
            &["src/app/page.tsx".to_string()],
            &config(dir.path().to_path_buf()),
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Implement),
        )
        .unwrap();
        assert_eq!(
            outcome.stop_reason,
            RunStopReason::RequiredArtifactsSatisfiedAfterTool
        );
        assert!(dir.path().join("src/app/layout.css").is_file());
        assert_eq!(outcome.changed_paths.len(), 2);
    }

    #[test]
    fn repeated_recoverable_tool_error_stops_before_max_iterations() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "ok").unwrap();
        let mut cfg = config(dir.path().to_path_buf());
        cfg.max_iterations = 8;
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Read", json!({"path":"workdir/a.txt"}))],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Read", json!({"path":"workdir/a.txt"}))],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Read", json!({"path":"workdir/a.txt"}))],
                prompt_tokens: None,
                completion_tokens: None,
            }),
        ]);
        let mut session = SessionSnapshot::new();
        let err = run_session(&mut fake, &mut session, "read a.txt", &cfg)
            .unwrap_err()
            .to_string();
        assert!(err.contains("recoverable tool error repeated"));
    }

    #[test]
    fn repeated_verify_policy_error_substitutes_expected_path_check() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        let events_path = dir.path().join(".anvil/runs/test/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        cfg.max_iterations = 5;
        let rejected = "npm run build | grep error";
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Bash", json!({"command": rejected}))],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Bash", json!({"command": rejected}))],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_options(
            &mut fake,
            &mut session,
            "Verify the current step.",
            &["package.json".to_string()],
            &cfg,
            &NOOP_UI,
            RunSessionOptions::plan_step(RunSessionStepKind::Verify),
        )
        .unwrap();

        assert_eq!(outcome.final_text, "done");
        let bash_result = session
            .messages
            .iter()
            .rfind(|message| message.role == "tool" && message.name.as_deref() == Some("Bash"))
            .map(|message| message.content.as_str())
            .unwrap_or_default();
        assert!(bash_result.contains("outcome: Success"), "{bash_result}");
        let events = event_values(&events_path);
        let substitution = events
            .iter()
            .find(|event| {
                event.get("event").and_then(Value::as_str) == Some("verify_command_substituted")
            })
            .expect("substitution event");
        assert_eq!(
            substitution.get("reason").and_then(Value::as_str),
            Some("policy_repetition")
        );
        assert_eq!(
            substitution.get("oracle_tier").and_then(Value::as_str),
            Some("degraded")
        );
        assert_eq!(
            substitution.get("substitute").and_then(Value::as_str),
            Some("test -f package.json")
        );
        assert!(
            events.iter().any(|event| {
                event.get("event").and_then(Value::as_str) == Some("step_oracle_tier_degraded")
            }),
            "{events:?}"
        );
        assert!(
            !events.iter().any(|event| {
                event.get("event").and_then(Value::as_str) == Some("loop_stop")
                    && event.get("reason").and_then(Value::as_str)
                        == Some("recoverable_tool_error_repeated")
            }),
            "{events:?}"
        );
    }

    #[test]
    fn unrelated_edits_do_not_reset_artifact_recovery_targeting() {
        let dir = tempfile::tempdir().unwrap();
        let contract = dir.path().join("contract.json");
        std::fs::write(
            &contract,
            r#"{"required_paths":["a.txt"],"verify_commands":[]}"#,
        )
        .unwrap();
        let mut cfg = config(dir.path().to_path_buf());
        cfg.completion_contract_path = Some(contract);
        cfg.max_iterations = 6;
        let mut fake = Fake::new(vec![
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"scratch1.txt","content":"x"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"scratch2.txt","content":"x"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"scratch3.txt","content":"x"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new(
                    "Write",
                    json!({"path":"a.txt","content":"ok"}),
                )],
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let outcome = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "create a.txt",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap();
        assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
    }

    #[test]
    fn artifact_recovery_event_records_target_path() {
        let dir = tempfile::tempdir().unwrap();
        let contract = dir.path().join("contract.json");
        let events = dir.path().join("events.jsonl");
        std::fs::write(
            &contract,
            r#"{"required_paths":["a.txt","b.txt"],"verify_commands":[]}"#,
        )
        .unwrap();
        let mut cfg = config(dir.path().to_path_buf());
        cfg.completion_contract_path = Some(contract);
        cfg.eval_events_path = Some(events.clone());
        cfg.max_iterations = 13;
        let mut replies = Vec::new();
        for _ in 0..12 {
            replies.push(Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Glob", json!({"pattern":"**/*"}))],
                prompt_tokens: None,
                completion_tokens: None,
            }));
        }
        let mut fake = Fake::new(replies);
        let mut session = SessionSnapshot::new();
        let err = run_session_with_outcome_with_ui(
            &mut fake,
            &mut session,
            "create required files",
            &[],
            &cfg,
            &NOOP_UI,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("artifact recovery exhausted"));
        let text = std::fs::read_to_string(events).unwrap();
        assert!(text.contains("\"target_path\":\"a.txt\""));
        assert!(text.contains("\"last_target_path\":\"a.txt\""));
    }

    /// Issue #1238: a dangerous command is no longer fatal on the first turn.
    /// It is refused without running, and the run stops only when the fixed
    /// per-run cap is reached. This replaces the old first-occurrence abort
    /// with a stricter check: zero side effects and cap termination.
    #[test]
    fn dangerous_command_is_bounded_by_the_run_cap() {
        let dir = tempfile::tempdir().unwrap();
        let marker = "dangerous_cap_ran.txt";
        let command = format!("rm -rf . && touch {marker}");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.max_iterations = 8;
        let reply = || {
            Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall::new("Bash", json!({ "command": command }))],
                prompt_tokens: None,
                completion_tokens: None,
            })
        };
        let mut fake = Fake::new(vec![reply(), reply(), reply(), reply()]);
        let mut session = SessionSnapshot::new();
        let err = run_session(&mut fake, &mut session, "run command", &cfg)
            .unwrap_err()
            .to_string();
        assert!(err.contains("recoverable tool error repeated"), "{err}");
        // Nothing ran: the refused command never touched the workspace.
        assert!(!dir.path().join(marker).exists());
    }
}
