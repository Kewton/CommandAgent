//! The step wall clock measured per structured stage (Issue #1195).
//!
//! A run with structured stages gets one cap per stage: the clock follows the
//! host ledger's snapshot at each batch, so a session that starts mid-run, a
//! stage sealed out of order, and an upstream invalidation all move the current
//! stage where the ledger moved it. The run is bounded by `cap * stage count`.
//! A run without a stage keeps the single cap measured from the session start,
//! read at the same moment as before, and its event is unchanged.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::context::{ContractEnforcement, RunSessionOptions, RunSessionStepKind};
use super::error::{RunSessionError, RunSessionErrorContext};
use super::state::{
    ContractObservation, ContractVerificationOutcome, TimeSink, VerifyFailureFeedback,
};
use super::{
    dependency_setup_status, emit_contract_observation_incomplete, reachability_action_labels,
    reanchored_verify_feedback_if_needed, render_minimal_recovery_stop_reason,
    save_minimal_recovery_handoff, terminal_verify_stop_reason,
};
use crate::config::{Config, StepWallClockCap};
use crate::eval_events;
use crate::minimal_loop::build_verifier;
use crate::minimal_loop::completion::{CompletionContract, format_verify_feedback_with_contract};
use crate::minimal_loop::dependency_setup::NodeDependencySetupAuthority;
use crate::minimal_loop::reachability::{
    assess_repair_reachability_at_root, reachability_failure_kind, reachability_recovery_reason,
};
use crate::minimal_loop::repair_progress::{
    RepairProgressVerdict, VerificationSignature, classify_repair_progress,
};
use crate::minimal_loop::repair_target::{
    RepairFollowThrough, RepairTarget, classify_repair_follow_through, classify_repair_target,
};
use crate::minimal_loop::verifier_bootstrap;
use crate::planner::structured_stages::contract::{StageContract, StageRunFacts};
use crate::planner::structured_stages::ledger::LedgerEntry;
use crate::planner::structured_stages::session_policy::StageBoundaryCopy;
use crate::planner::structured_stages::{StageNote, StageRun, stage_boundary_copy};

/// Which bound ended the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClockBound {
    PerStage,
    Run,
}

impl ClockBound {
    fn as_str(self) -> &'static str {
        match self {
            Self::PerStage => "per_stage",
            Self::Run => "run",
        }
    }
}

/// One declared stage: its ID, its target IDs, and what the ledger seals now.
#[derive(Debug, Clone)]
struct ClockStage {
    id: String,
    targets: Vec<String>,
    sealed: BTreeSet<String>,
    complete: bool,
}

/// The ledger view this session reads, exactly as `fresh_per_stage` does.
struct Sampler {
    run: Arc<StageRun>,
}

/// The clock for one session. It reads the declared stage set and the ledger
/// once, then advances on the stage progress the loop already receives.
pub(crate) struct StageWallClock {
    cap: Duration,
    source: String,
    stages: Option<Vec<ClockStage>>,
    sampler: Option<Sampler>,
    run_started: Instant,
    stage_started: Instant,
    current_stage: usize,
    exhausted: Option<ClockBound>,
    exhausted_stage: usize,
    stage_sinks: BTreeMap<String, Vec<TimeSink>>,
}

impl StageWallClock {
    pub(crate) fn start(config: &Config, options: &RunSessionOptions, now: Instant) -> Self {
        let (cap, source) = effective_cap(config, options);
        let (stages, sampler) = declared_stages(config);
        let current_stage = stages.as_ref().map_or(0, |stages| first_open(stages));
        Self {
            cap,
            source,
            stages,
            sampler,
            run_started: now,
            stage_started: now,
            current_stage,
            exhausted: None,
            exhausted_stage: 0,
            stage_sinks: BTreeMap::new(),
        }
    }

    #[cfg(test)]
    fn for_test(
        cap: Duration,
        source: &str,
        stages: Option<Vec<ClockStage>>,
        now: Instant,
    ) -> Self {
        Self {
            cap,
            source: source.to_string(),
            stages,
            sampler: None,
            run_started: now,
            stage_started: now,
            current_stage: 0,
            exhausted: None,
            exhausted_stage: 0,
            stage_sinks: BTreeMap::new(),
        }
    }

    /// The clock that ended the run, if any. A stage that finished past its own
    /// allowance is remembered even though the next check has not run yet.
    pub(crate) fn verdict(&self, now: Instant) -> Option<ClockBound> {
        if let Some(bound) = self.exhausted {
            return Some(bound);
        }
        if now.duration_since(self.stage_started) >= self.cap {
            return Some(ClockBound::PerStage);
        }
        let run_cap = self.cap.saturating_mul(self.stage_count() as u32);
        (now.duration_since(self.run_started) >= run_cap).then_some(ClockBound::Run)
    }

    pub(crate) fn elapsed(&self, now: Instant) -> Duration {
        now.duration_since(self.stage_started)
    }

    /// Ends the run with the wall-clock reason when the bound fired. The caller
    /// is wiring: the judgment, the dominant sink, and the record are here.
    pub(crate) fn stop_if_exhausted(
        &self,
        now: Instant,
        config: &Config,
        options: &RunSessionOptions,
        time_sinks: &[TimeSink],
    ) -> anyhow::Result<()> {
        let Some(bound) = self.verdict(now) else {
            return Ok(());
        };
        let dominant = self.dominant(bound, time_sinks);
        let mut event = json!({
            "event": "loop_stop",
            "reason": "step_wall_clock_exhausted",
            "elapsed_ms": self.elapsed(now).as_millis(),
            "cap_ms": self.cap.as_millis(),
            "dominant_time_sink": dominant,
            "top_time_sinks": time_sinks,
            "session_scope": options.scope.as_str(),
            "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
            "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
        });
        self.extend_event(now, bound, &mut event);
        crate::eval_events::emit(config.eval_events_path.as_deref(), event);
        anyhow::bail!("step_wall_clock_exhausted: {dominant}")
    }

    /// The same, only for a structured run. A run with no stage keeps the old
    /// timing exactly: it is checked at the iteration top only.
    pub(crate) fn stop_if_structured_exhausted(
        &self,
        now: Instant,
        config: &Config,
        options: &RunSessionOptions,
        time_sinks: &[TimeSink],
    ) -> anyhow::Result<()> {
        if self.stages.is_none() {
            return Ok(());
        }
        self.stop_if_exhausted(now, config, options, time_sinks)
    }

    /// The provider's own timeout, shortened to the stage's remaining time for a
    /// structured run. A no-stage run gets the unchanged config.
    pub(crate) fn provider_config<'a>(&self, config: &'a Config, now: Instant) -> Cow<'a, Config> {
        if self.stages.is_none() {
            return Cow::Borrowed(config);
        }
        let remaining = self
            .cap
            .saturating_sub(now.duration_since(self.stage_started));
        let secs = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
        let secs = secs.max(1).min(config.chat_timeout_secs);
        if secs >= config.chat_timeout_secs {
            return Cow::Borrowed(config);
        }
        let mut scoped = config.clone();
        scoped.chat_timeout_secs = secs;
        Cow::Owned(scoped)
    }

    /// Whether a structured run's stage is already over while a tool runs.
    pub(crate) fn structured_expired(&self, now: Instant) -> bool {
        self.stages.is_some() && self.verdict(now).is_some()
    }

    /// The shorter of the stage's and the run's remaining time, for a wait that
    /// can be cut at a millisecond deadline. `None` for a run with no stage.
    pub(crate) fn wait_budget(&self, now: Instant) -> Option<Duration> {
        self.stages.as_ref()?;
        let stage = self
            .cap
            .saturating_sub(now.duration_since(self.stage_started));
        let run = self
            .cap
            .saturating_mul(self.stage_count() as u32)
            .saturating_sub(now.duration_since(self.run_started));
        Some(stage.min(run))
    }

    pub(crate) fn current_stage_id(&self) -> Option<&str> {
        let stages = self.stages.as_ref()?;
        stages
            .get(self.current_stage)
            .map(|stage| stage.id.as_str())
    }

    /// Keeps a sink with the stage it was spent in, for the per-stage stop.
    pub(crate) fn record_sink(&mut self, stage: Option<&str>, sink: TimeSink) {
        if self.stages.is_none() {
            return;
        }
        let Some(stage) = stage else {
            return;
        };
        let sinks = self.stage_sinks.entry(stage.to_string()).or_default();
        super::record_time_sink(sinks, sink);
    }

    /// Takes in what the tool batch's stage calls did. The ledger snapshot is
    /// the authority for which stages are sealed and which one is current. The
    /// stage clock restarts only when the current stage (the first uncompleted)
    /// changes; a later, independent stage sealing does not move it. A stage
    /// that finished past its allowance (or the run past its product bound) is
    /// remembered as the reason to stop.
    pub(crate) fn observe_stage_notes(&mut self, notes: &[StageNote], now: Instant) {
        if self.stages.is_none() {
            return;
        }
        if let Some(sampler) = self.sampler.as_mut() {
            for note in notes {
                let _ = sampler.run.note_call(&note.target, note.progress);
            }
        }
        let previous_complete = self
            .stages
            .as_ref()
            .map(|stages| {
                stages
                    .iter()
                    .filter(|stage| stage.complete)
                    .map(|stage| stage.id.clone())
                    .collect::<BTreeSet<_>>()
            })
            .unwrap_or_default();
        let current_before = self.current_stage;
        let current_before_id = self
            .stages
            .as_ref()
            .and_then(|stages| stages.get(current_before))
            .map(|stage| stage.id.clone());
        let copy = self
            .sampler
            .as_ref()
            .and_then(|sampler| stage_boundary_copy(&sampler.run));
        let (completed_now, current_after, count) = {
            let stages = self.stages.as_mut().expect("checked above");
            match copy.as_ref() {
                Some(copy) => apply_copy(stages, copy),
                None => {
                    let _ = apply_notes(stages, notes);
                }
            }
            let completed_now = stages
                .iter()
                .filter(|stage| stage.complete && !previous_complete.contains(&stage.id))
                .map(|stage| stage.id.clone())
                .collect::<Vec<_>>();
            let current = first_open(stages);
            (completed_now, current, stages.len().max(1))
        };
        let current_after_id = self
            .stages
            .as_ref()
            .and_then(|stages| stages.get(current_after))
            .map(|stage| stage.id.clone());
        self.current_stage = current_after;
        if completed_now.is_empty() {
            return;
        }
        if now.duration_since(self.stage_started) >= self.cap {
            self.exhausted = Some(ClockBound::PerStage);
            self.exhausted_stage = current_before;
            return;
        }
        if now.duration_since(self.run_started) >= self.cap.saturating_mul(count as u32) {
            self.exhausted = Some(ClockBound::Run);
            self.exhausted_stage = current_before;
            return;
        }
        if current_after_id != current_before_id {
            self.stage_started = now;
        }
    }

    /// Adds the effective cap, its source, and the stage to a
    /// `step_wall_clock_exhausted` record. A run with no structured stage adds
    /// nothing, so its record stays byte-identical.
    pub(crate) fn extend_event(&self, now: Instant, bound: ClockBound, event: &mut Value) {
        let Some(stages) = self.stages.as_ref() else {
            return;
        };
        let stage_index = self.stage_index();
        let stage = stages
            .get(stage_index)
            .map(|stage| stage.id.as_str())
            .unwrap_or("");
        let fields = json!({
            "effective_cap_ms": self.cap.as_millis(),
            "cap_source": self.source,
            "bound": bound.as_str(),
            "stage": stage,
            "stage_index": stage_index + 1,
            "stage_count": stages.len(),
            "run_cap_ms": self.cap.saturating_mul(stages.len() as u32).as_millis(),
            "run_elapsed_ms": now.duration_since(self.run_started).as_millis(),
            "stage_elapsed_ms": now.duration_since(self.stage_started).as_millis(),
        });
        if let (Some(object), Some(fields)) = (event.as_object_mut(), fields.as_object()) {
            object.extend(fields.clone());
        }
    }

    fn stage_index(&self) -> usize {
        if self.exhausted.is_some() {
            self.exhausted_stage
        } else {
            self.current_stage
        }
    }

    fn dominant(&self, bound: ClockBound, time_sinks: &[TimeSink]) -> String {
        if bound == ClockBound::PerStage
            && let Some(sinks) = self.stage_sinks_for()
            && !sinks.is_empty()
        {
            return super::dominant_time_sink_text(sinks);
        }
        super::dominant_time_sink_text(time_sinks)
    }

    fn stage_sinks_for(&self) -> Option<&[TimeSink]> {
        let stages = self.stages.as_ref()?;
        let id = stages.get(self.stage_index())?.id.as_str();
        self.stage_sinks.get(id).map(Vec::as_slice)
    }

    fn stage_count(&self) -> usize {
        self.stages.as_ref().map_or(1, |stages| stages.len().max(1))
    }
}

fn first_open(stages: &[ClockStage]) -> usize {
    stages
        .iter()
        .position(|stage| !stage.complete)
        .unwrap_or(stages.len().saturating_sub(1))
}

fn apply_copy(stages: &mut [ClockStage], copy: &StageBoundaryCopy) {
    for stage in stages.iter_mut() {
        let Some(copied) = copy.stages.iter().find(|copied| copied.id == stage.id) else {
            continue;
        };
        stage.sealed = copied
            .targets
            .iter()
            .filter(|target| target.sealed)
            .map(|target| target.target.clone())
            .collect();
        stage.complete =
            !copied.targets.is_empty() && copied.targets.iter().all(|target| target.sealed);
    }
}

/// The fallback when the ledger is not held yet: a sealed target is progress.
fn apply_notes(stages: &mut [ClockStage], notes: &[StageNote]) -> bool {
    let mut changed = false;
    for note in notes.iter().filter(|note| note.progress) {
        if let Some(stage) = stages
            .iter_mut()
            .find(|stage| stage.id == note.target.stage)
            && !stage.complete
        {
            stage.sealed.insert(note.target.target.clone());
            if !stage.targets.is_empty()
                && stage
                    .targets
                    .iter()
                    .all(|target| stage.sealed.contains(target))
            {
                stage.complete = true;
                changed = true;
            }
        }
    }
    changed
}

fn effective_cap(config: &Config, options: &RunSessionOptions) -> (Duration, String) {
    effective_cap_with(config, options, StepWallClockCap::from_environment())
}

/// CLI > environment > preset > default. The environment is read here, when the
/// session starts, exactly where the pre-#1195 leaf read it, even when config
/// resolution already recorded an environment value.
fn effective_cap_with(
    config: &Config,
    options: &RunSessionOptions,
    environment: Option<StepWallClockCap>,
) -> (Duration, String) {
    if let Some(cap) = options.step_wall_clock_cap {
        return (cap, "override".to_string());
    }
    let resolved = &config.field_sources.step_wall_clock_cap;
    if resolved.source == "flag" {
        return (resolved.cap, resolved.source.clone());
    }
    if let Some(environment) = environment {
        return (environment.cap, environment.source);
    }
    if resolved.source == "env" {
        return (StepWallClockCap::default().cap, "default".to_string());
    }
    (resolved.cap, resolved.source.clone())
}

/// The declared stage set of this session, read once through the same admission
/// the session uses, and the ledger sampler that keeps it current. Nothing is
/// opened or written before the first stage call. A run whose profile may not
/// hold stages is skipped.
fn declared_stages(config: &Config) -> (Option<Vec<ClockStage>>, Option<Sampler>) {
    use crate::tools::profile_tools::selection;
    let Some(_may_hold) = selection::selection_that_may_hold_stages(&config.profile) else {
        return (None, None);
    };
    let Some(admitted) =
        crate::tools::profile_tools::admit_selected(&config.workspace_root, &config.profile, None)
            .ok()
            .flatten()
    else {
        return (None, None);
    };
    let Some(run) = admitted.stage_run() else {
        return (None, None);
    };
    let facts = StageRunFacts::of_session(config);
    let Ok(contract) = run.judge_run(facts, &config.state_dir) else {
        return (None, None);
    };
    if run
        .bind_session(facts, &config.state_dir, LedgerEntry::of_config(config))
        .is_err()
    {
        return (None, None);
    }
    let mut stages = clock_stages(&contract);
    let initial = stage_boundary_copy(&run);
    if let Some(copy) = initial.as_ref() {
        apply_copy(&mut stages, copy);
    }
    (Some(stages), Some(Sampler { run }))
}

fn clock_stages(contract: &StageContract) -> Vec<ClockStage> {
    contract
        .stages()
        .iter()
        .map(|stage| ClockStage {
            id: stage.id.clone(),
            targets: stage
                .targets
                .iter()
                .map(|target| target.key.target.clone())
                .collect(),
            sealed: BTreeSet::new(),
            complete: false,
        })
        .collect()
}

fn verify_emit(cancelled: Option<&AtomicBool>, path: Option<&Path>, event: Value) {
    if cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return;
    }
    eval_events::emit(path, event);
}

#[allow(clippy::too_many_arguments, reason = "same borrows plus enforcement")]
pub(crate) fn verify_completion_contract_with_enforcement_cancellable(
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
    cancelled: Option<&AtomicBool>,
) -> anyhow::Result<ContractVerificationOutcome> {
    *verify_attempts += 1;
    let (report, build_verifier_lifecycles) = contract
        .verify_with_goal_observed_with_setup_authority(root, goal, setup_authority, offline);
    let build_verifier_observations = build_verifier_lifecycles
        .iter()
        .map(|lifecycle| lifecycle.final_observation().clone())
        .collect::<Vec<_>>();
    let runtime_acceptance = contract.runtime_acceptance_report(root);
    let ok = report.is_pass();
    let (signature, verdict) = classify_repair_progress(previous_signature, &report, had_edit);
    let repair_target = classify_repair_target(&report);
    let repair_follow_through = previous_target
        .map(|target| classify_repair_follow_through(target, repair_turn_changed_paths));
    let repair_follow_through_label = repair_follow_through
        .map(RepairFollowThrough::as_str)
        .unwrap_or("");
    let repair_failure_kind = repair_follow_through
        .and_then(RepairFollowThrough::failure_kind)
        .unwrap_or("");
    let repair_target_followed = repair_follow_through.map(RepairFollowThrough::followed);
    let previous_repair_target = previous_target.map(RepairTarget::as_str).unwrap_or("");
    let build_verifier_required = build_verifier_lifecycles
        .iter()
        .any(|lifecycle| lifecycle.requirement.required_for_completion);
    let build_verifier_attempted = build_verifier_lifecycles.iter().any(|lifecycle| {
        lifecycle.before_setup.attempted
            || lifecycle
                .after_setup
                .as_ref()
                .is_some_and(|observation| observation.attempted)
            || lifecycle
                .setup
                .as_ref()
                .is_some_and(|setup| setup.attempted)
    });
    let build_verifier_statuses = build_verifier_observations
        .iter()
        .map(|observation| format!("{}:{}", observation.command, observation.status_str()))
        .collect::<Vec<_>>();
    let dependency_setup_status = dependency_setup_status(&build_verifier_lifecycles);
    let verifier_bootstrap_state = verifier_bootstrap::state_from_lifecycles(
        build_verifier_required,
        &build_verifier_lifecycles,
    );
    let reachability = assess_repair_reachability_at_root(
        Some(root),
        &report,
        Some(contract),
        setup_authority,
        offline,
    );
    verify_emit(
        cancelled,
        eval_events_path,
        json!({
            "event": "completion_verify",
            "ok": ok,
            "attempt": *verify_attempts,
            "repair_cap": contract.verify_repair_cap,
            "contract_enforcement": options.contract_enforcement_label(),
            "session_scope": options.scope.as_str(),
            "step_kind": options.step_kind.map(RunSessionStepKind::as_str).unwrap_or(""),
            "phase_scope": options.phase_scope.as_deref().unwrap_or(""),
            "missing_paths": report.missing_paths.clone(),
            "command_failures": report.command_failures.len(),
            "verifier_command_false_negatives": report.verifier_command_false_negatives.clone(),
            "dependency_missing": report.dependency_missing.clone(),
            "compile_errors": report.compile_errors.clone(),
            "profile": contract.profile.as_deref().unwrap_or(""),
            "profile_failures": report.profile_failures.clone(),
            "required_capabilities": contract.required_capabilities.clone(),
            "required_evidence": contract.required_evidence.clone(),
            "required_obligations": contract.required_obligations.clone(),
            "missing_capabilities": runtime_acceptance.missing_capabilities.clone(),
            "missing_evidence": runtime_acceptance.missing_evidence.clone(),
            "missing_obligations": runtime_acceptance.missing_obligations.clone(),
            "weak_evidence": runtime_acceptance.weak_evidence.clone(),
            "evidence_tiers": runtime_acceptance.evidence_tiers.clone(),
            "artifact_obligations": runtime_acceptance.artifact_obligations.clone(),
            "capability_evidence_bindings": runtime_acceptance.capability_evidence_bindings.clone(),
            "obligation_repair_targets": runtime_acceptance.obligation_repair_targets.clone(),
            "inconclusive_reasons": runtime_acceptance.inconclusive_reasons.clone(),
            "browser_readiness_status": runtime_acceptance.browser_readiness_status.clone(),
            "browser_readiness_evidence_path": runtime_acceptance.browser_readiness_evidence_path.clone(),
            "interaction_evidence_status": runtime_acceptance.interaction_evidence_status.clone(),
            "interaction_evidence_path": runtime_acceptance.interaction_evidence_path.clone(),
            "runtime_acceptance_passed": runtime_acceptance.passed,
            "runtime_acceptance_inconclusive": runtime_acceptance.inconclusive,
            "runtime_acceptance_primary_reason": eval_events::body_snippet(&runtime_acceptance.primary_reason),
            "deferred_verify_requirements": contract.deferred_status_summary(root, goal),
            "build_verifier_required": build_verifier_required,
            "build_verifier_attempted": build_verifier_attempted,
            "build_verifier_statuses": build_verifier_statuses,
            "build_verifier_observations": build_verifier_observations.clone(),
            "build_verifier_lifecycle": build_verifier_lifecycles.clone(),
            "dependency_setup_status": dependency_setup_status,
            "dependency_setup_authority": setup_authority.as_str(),
            "verifier_bootstrap_state": verifier_bootstrap_state.as_str(),
            "repair_reachable": reachability.reachable,
            "reachable": reachability.reachable,
            "viable_actions": reachability_action_labels(&reachability),
            "blocked_requirements": reachability.blocked_requirements.clone(),
            "repair_target": repair_target.as_str(),
            "primary_reason": eval_events::body_snippet(&report.primary_reason()),
            "failure_signature": signature.label(),
            "repair_progress": verdict.as_str(),
        }),
    );
    if previous_target.is_some() {
        verify_emit(
            cancelled,
            eval_events_path,
            json!({
                "event": "step_verify_repair",
                "mode": "minimal-loop",
                "attempt": *verify_attempts,
                "ok": ok,
                "repair_target": repair_target.as_str(),
                "previous_repair_target": previous_repair_target,
                "repair_target_followed": repair_target_followed,
                "target_relation": repair_follow_through_label,
                "repair_follow_through": repair_follow_through_label,
                "failure_kind": repair_failure_kind,
                "changed_paths_before": changed_paths_before,
                "changed_paths_after": changed_paths_after,
                "repair_turn_changed_paths": repair_turn_changed_paths,
                "allowed_action": previous_target.map(RepairTarget::allowed_action).unwrap_or(""),
                "primary_reason": eval_events::body_snippet(&report.primary_reason()),
            }),
        );
    }
    for lifecycle in &build_verifier_lifecycles {
        build_verifier::emit_dependency_build_lifecycle(
            eval_events_path,
            "minimal-loop",
            None,
            lifecycle,
        );
    }
    if ok {
        return Ok(ContractVerificationOutcome::Satisfied);
    }
    if !reachability.reachable {
        let failure_kind = reachability_failure_kind(&reachability).to_string();
        let recovery_reason = reachability_recovery_reason(&reachability);
        if options.contract_enforcement == ContractEnforcement::Observe {
            let observation = ContractObservation::from_report(&report, &runtime_acceptance);
            emit_contract_observation_incomplete(
                eval_events_path,
                options,
                contract,
                &observation,
                *verify_attempts,
                "repair_unreachable",
                &reachability.blocked_requirements,
            );
            return Ok(ContractVerificationOutcome::ObservationIncomplete(
                observation,
            ));
        }
        let recovery_paths = save_minimal_recovery_handoff(
            root,
            eval_events_path,
            contract,
            goal,
            &failure_kind,
            &recovery_reason,
            &report,
            changed_paths_after,
            repair_target,
        );
        verify_emit(
            cancelled,
            eval_events_path,
            json!({
                "event": "repair_unreachable",
                "mode": "minimal-loop",
                "reason": failure_kind,
                "blocked_requirements": reachability.blocked_requirements.clone(),
                "viable_actions": reachability_action_labels(&reachability),
                "repair_target": repair_target.as_str(),
                "primary_reason": eval_events::body_snippet(&recovery_reason),
                "recovery_prompt_path": recovery_paths
                    .as_ref()
                    .map(|paths| paths.prompt_path.clone())
                    .unwrap_or_default(),
                "recovery_ultra_plan_path": recovery_paths
                    .as_ref()
                    .map(|paths| paths.yaml_path.clone())
                    .unwrap_or_default(),
                "recovery_yaml_missing": recovery_paths.is_none(),
            }),
        );
        verify_emit(
            cancelled,
            eval_events_path,
            json!({
                "event": "loop_stop",
                "reason": failure_kind,
                "verify_attempts": *verify_attempts,
                "primary_reason": eval_events::body_snippet(&recovery_reason),
                "repair_target": repair_target.as_str(),
                "repair_reachable": false,
                "blocked_requirements": reachability.blocked_requirements.clone(),
                "recovery_prompt_path": recovery_paths
                    .as_ref()
                    .map(|paths| paths.prompt_path.clone())
                    .unwrap_or_default(),
                "recovery_ultra_plan_path": recovery_paths
                    .as_ref()
                    .map(|paths| paths.yaml_path.clone())
                    .unwrap_or_default(),
                "recovery_yaml_missing": recovery_paths.is_none(),
            }),
        );
        return Err(RunSessionError::new(
            render_minimal_recovery_stop_reason(
                format!("completion contract verify repair unreachable: {recovery_reason}"),
                recovery_paths.as_ref(),
            ),
            RunSessionErrorContext::from_runtime_acceptance(&runtime_acceptance, repair_target),
        )
        .into());
    }
    if previous_signature.is_some() {
        verify_emit(
            cancelled,
            eval_events_path,
            json!({
                "event": "verify_repair_progress",
                "verdict": verdict.as_str(),
                "previous_signature": previous_signature.map(VerificationSignature::label).unwrap_or_default(),
                "current_signature": signature.label(),
                "had_edit": had_edit,
            }),
        );
    }
    let effective_repair_cap =
        if previous_signature.is_some() && matches!(verdict, RepairProgressVerdict::Improved) {
            contract.verify_repair_cap.saturating_add(1)
        } else {
            contract.verify_repair_cap
        };
    if *verify_attempts >= effective_repair_cap {
        let stop_reason = terminal_verify_stop_reason(
            &report,
            &signature,
            previous_signature,
            verdict,
            repair_target,
        );
        if options.contract_enforcement == ContractEnforcement::Observe {
            let observation = ContractObservation::from_report(&report, &runtime_acceptance);
            emit_contract_observation_incomplete(
                eval_events_path,
                options,
                contract,
                &observation,
                *verify_attempts,
                &stop_reason,
                &reachability.blocked_requirements,
            );
            return Ok(ContractVerificationOutcome::ObservationIncomplete(
                observation,
            ));
        }
        let recovery_paths = save_minimal_recovery_handoff(
            root,
            eval_events_path,
            contract,
            goal,
            &stop_reason,
            &report.primary_reason(),
            &report,
            changed_paths_after,
            repair_target,
        );
        verify_emit(
            cancelled,
            eval_events_path,
            json!({
                "event": "loop_stop",
                "reason": stop_reason,
                "verify_attempts": *verify_attempts,
                "primary_reason": eval_events::body_snippet(&report.primary_reason()),
                "missing_capabilities": runtime_acceptance.missing_capabilities.clone(),
                "missing_evidence": runtime_acceptance.missing_evidence.clone(),
                "missing_obligations": runtime_acceptance.missing_obligations.clone(),
                "weak_evidence": runtime_acceptance.weak_evidence.clone(),
                "inconclusive_reasons": runtime_acceptance.inconclusive_reasons.clone(),
                "browser_readiness_status": runtime_acceptance.browser_readiness_status.clone(),
                "browser_readiness_evidence_path": runtime_acceptance.browser_readiness_evidence_path.clone(),
                "interaction_evidence_status": runtime_acceptance.interaction_evidence_status.clone(),
                "interaction_evidence_path": runtime_acceptance.interaction_evidence_path.clone(),
                "runtime_acceptance_inconclusive": runtime_acceptance.inconclusive,
                "repair_progress": verdict.as_str(),
                "failure_signature": signature.label(),
                "repair_target": repair_target.as_str(),
                "previous_repair_target": previous_repair_target,
                "repair_target_followed": repair_target_followed,
                "target_relation": repair_follow_through_label,
                "repair_follow_through": repair_follow_through_label,
                "changed_paths_before": changed_paths_before,
                "changed_paths_after": changed_paths_after,
                "repair_turn_changed_paths": repair_turn_changed_paths,
                "dependency_setup_status": dependency_setup_status,
                "verifier_bootstrap_state": verifier_bootstrap_state.as_str(),
                "recovery_prompt_path": recovery_paths
                    .as_ref()
                    .map(|paths| paths.prompt_path.clone())
                    .unwrap_or_default(),
                "recovery_ultra_plan_path": recovery_paths
                    .as_ref()
                    .map(|paths| paths.yaml_path.clone())
                    .unwrap_or_default(),
                "recovery_yaml_missing": recovery_paths.is_none(),
                "build_verifier_lifecycle": build_verifier_lifecycles.clone(),
                "build_verifier_statuses": build_verifier_observations
                    .iter()
                    .map(|observation| format!("{}:{}", observation.command, observation.status_str()))
                    .collect::<Vec<_>>(),
            }),
        );
        return Err(RunSessionError::new(
            render_minimal_recovery_stop_reason(
                format!(
                    "completion contract verify failed after {} attempts: {}",
                    *verify_attempts,
                    report.primary_reason()
                ),
                recovery_paths.as_ref(),
            ),
            RunSessionErrorContext::from_runtime_acceptance(&runtime_acceptance, repair_target),
        )
        .into());
    }
    let feedback = reanchored_verify_feedback_if_needed(
        format_verify_feedback_with_contract(&report, Some(contract)),
        root,
        repair_follow_through,
        repair_target,
        &report,
        contract,
        &runtime_acceptance,
    );
    Ok(ContractVerificationOutcome::NeedsRepair(
        VerifyFailureFeedback {
            feedback,
            signature,
            target: repair_target,
            error_context: RunSessionErrorContext::from_runtime_acceptance(
                &runtime_acceptance,
                repair_target,
            ),
        },
    ))
}

#[allow(
    clippy::too_many_arguments,
    reason = "the verify function's own borrows"
)]
pub(crate) fn verify_with_clock(
    step_wall_clock: &StageWallClock,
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
    config: &Config,
    options: &RunSessionOptions,
    time_sinks: &[TimeSink],
) -> anyhow::Result<ContractVerificationOutcome> {
    let Some(budget) = step_wall_clock.wait_budget(Instant::now()) else {
        return verify_completion_contract_with_enforcement_cancellable(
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
            options,
            None,
        );
    };
    let root = root.to_path_buf();
    let thread_events = eval_events_path.map(Path::to_path_buf);
    let contract = contract.clone();
    let goal = goal.to_string();
    let mut attempts = *verify_attempts;
    let previous_signature = previous_signature.cloned();
    let before = changed_paths_before.to_vec();
    let after = changed_paths_after.to_vec();
    let repair = repair_turn_changed_paths.to_vec();
    let thread_options = options.clone();
    let cancelled = Arc::new(AtomicBool::new(false));
    let thread_cancelled = cancelled.clone();
    let before_children = direct_children();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = verify_completion_contract_with_enforcement_cancellable(
            &root,
            thread_events.as_deref(),
            &contract,
            &goal,
            &mut attempts,
            previous_signature.as_ref(),
            previous_target,
            &before,
            &after,
            &repair,
            had_edit,
            setup_authority,
            offline,
            &thread_options,
            Some(&thread_cancelled),
        );
        let _ = sender.send((result, attempts));
    });
    match receiver.recv_timeout(budget) {
        Ok((result, attempts)) => {
            *verify_attempts = attempts;
            result
        }
        Err(_) => {
            cancelled.store(true, Ordering::SeqCst);
            stop_verification_children(&before_children);
            step_wall_clock.stop_if_structured_exhausted(
                Instant::now(),
                config,
                options,
                time_sinks,
            )?;
            anyhow::bail!("completion verification did not finish within the step wall clock")
        }
    }
}

/// Stops the verification's own child processes when the deadline fires. Only
/// children that appeared after `before` are touched; a child this process
/// already had is left alone. The verifier waits for the killed child; its
/// thread's result is discarded and it writes no event after the stop.
fn stop_verification_children(before: &[u32]) {
    for pid in direct_children() {
        if !before.contains(&pid) {
            let _ = crate::bounded_process::terminate_process_group_by_pid(pid);
        }
    }
}

#[cfg(target_os = "macos")]
fn direct_children() -> Vec<u32> {
    let mut pids = [0 as libc::pid_t; 64];
    // SAFETY: the buffer is sized for 64 pid_t values and the call only fills
    // it with the caller's direct children.
    let bytes = unsafe {
        libc::proc_listchildpids(
            libc::getpid(),
            pids.as_mut_ptr().cast(),
            std::mem::size_of_val(&pids) as libc::c_int,
        )
    };
    if bytes <= 0 {
        return Vec::new();
    }
    let count = (bytes as usize) / std::mem::size_of::<libc::pid_t>();
    pids.iter()
        .take(count)
        .copied()
        .filter(|pid| *pid > 1)
        .map(|pid| pid as u32)
        .collect()
}

#[cfg(target_os = "linux")]
fn direct_children() -> Vec<u32> {
    let pid = std::process::id();
    std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|pid| pid.parse::<u32>().ok())
        .filter(|pid| *pid > 1)
        .collect()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn direct_children() -> Vec<u32> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use super::{
        ClockBound, ClockStage, StageWallClock, apply_copy, effective_cap_with, first_open,
    };
    use crate::config::StepWallClockCap;
    use crate::minimal_loop::loop_run::RunSessionOptions;
    use crate::planner::structured_stages::StageNote;
    use crate::planner::structured_stages::contract::TargetKey;
    use crate::planner::structured_stages::session_policy::{
        StageBoundaryCopy, StageCopy, TargetCopy,
    };
    use crate::tools::profile_tools::effects::config_for_test;

    fn stage(id: &str, targets: &[&str]) -> ClockStage {
        ClockStage {
            id: id.to_string(),
            targets: targets.iter().map(|target| (*target).to_string()).collect(),
            sealed: Default::default(),
            complete: false,
        }
    }

    fn note(stage: &str, target: &str) -> StageNote {
        StageNote {
            target: TargetKey {
                stage: stage.to_string(),
                target: target.to_string(),
            },
            progress: true,
        }
    }

    fn three_stages() -> Vec<ClockStage> {
        vec![
            stage("upper", &["a"]),
            stage("middle", &["b"]),
            stage("third", &["c"]),
        ]
    }

    /// With no stage, the one cap measured from the start is today's behavior,
    /// and the event gets no new field.
    #[test]
    fn without_a_stage_the_single_cap_and_the_event_are_unchanged() {
        let start = Instant::now();
        let clock = StageWallClock::for_test(Duration::from_millis(100), "default", None, start);
        assert_eq!(clock.verdict(start + Duration::from_millis(99)), None);
        assert_eq!(
            clock.verdict(start + Duration::from_millis(100)),
            Some(ClockBound::PerStage)
        );
        let mut event = serde_json::json!({"event": "loop_stop"});
        clock.extend_event(start, ClockBound::PerStage, &mut event);
        assert_eq!(event, serde_json::json!({"event": "loop_stop"}));
    }

    /// Each stage gets its own cap: a total past the single cap does not stop a
    /// run whose stages are each under it.
    #[test]
    fn each_stage_restarts_the_clock_and_the_run_keeps_its_product_bound() {
        let start = Instant::now();
        let mut clock = StageWallClock::for_test(
            Duration::from_millis(100),
            "env",
            Some(three_stages()),
            start,
        );
        clock.observe_stage_notes(&[note("upper", "a")], start + Duration::from_millis(80));
        assert_eq!(first_open(clock.stages.as_ref().unwrap()), 1);
        assert_eq!(clock.verdict(start + Duration::from_millis(160)), None);
        clock.observe_stage_notes(&[note("middle", "b")], start + Duration::from_millis(160));
        clock.observe_stage_notes(&[note("third", "c")], start + Duration::from_millis(240));
        assert_eq!(
            clock.verdict(start + Duration::from_millis(240)),
            None,
            "three stages of 80 ms pass a 100 ms per-stage cap"
        );
        let mut event = serde_json::json!({"event": "loop_stop"});
        clock.extend_event(
            start + Duration::from_millis(240),
            ClockBound::PerStage,
            &mut event,
        );
        assert_eq!(event["stage_count"], 3);
        assert_eq!(event["run_cap_ms"], 300);
        assert_eq!(event["cap_source"], "env");
    }

    /// A stage that seals past its allowance is the reason to stop, and the
    /// record names that stage.
    #[test]
    fn a_stage_over_its_allowance_stops_and_names_the_stage() {
        let start = Instant::now();
        let mut clock = StageWallClock::for_test(
            Duration::from_millis(100),
            "flag",
            Some(vec![stage("only", &["main"])]),
            start,
        );
        clock.observe_stage_notes(&[note("only", "main")], start + Duration::from_millis(150));
        assert_eq!(
            clock.verdict(start + Duration::from_millis(150)),
            Some(ClockBound::PerStage)
        );
        let mut event = serde_json::json!({"event": "loop_stop"});
        clock.extend_event(
            start + Duration::from_millis(150),
            ClockBound::PerStage,
            &mut event,
        );
        assert_eq!(event["stage"], "only");
        assert_eq!(event["stage_index"], 1);
        assert_eq!(event["bound"], "per_stage");
        assert_eq!(event["stage_count"], 1);
    }

    /// The product bound still ends a run whose stages all stayed under it.
    #[test]
    fn the_run_bound_is_the_per_stage_cap_times_the_stage_count() {
        let start = Instant::now();
        let mut clock = StageWallClock::for_test(
            Duration::from_millis(100),
            "preset:slow",
            Some(three_stages()),
            start,
        );
        clock.stage_started = start + Duration::from_millis(290);
        assert_eq!(
            clock.verdict(start + Duration::from_millis(350)),
            Some(ClockBound::Run)
        );
    }

    /// A later, independent stage sealing does not restart the current stage's
    /// clock; only a change of the current stage (the first uncompleted) does.
    #[test]
    fn a_later_stage_sealing_does_not_restart_the_current_stage_clock() {
        let start = Instant::now();
        let mut clock = StageWallClock::for_test(
            Duration::from_millis(100),
            "env",
            Some(three_stages()),
            start,
        );
        clock.observe_stage_notes(&[note("third", "c")], start + Duration::from_millis(80));
        assert_eq!(
            clock.elapsed(start + Duration::from_millis(150)),
            Duration::from_millis(150),
            "the upper stage's clock was not restarted"
        );
        assert_eq!(
            clock.verdict(start + Duration::from_millis(150)),
            Some(ClockBound::PerStage),
            "the upper stage's cap still ends the run"
        );
    }

    /// The environment is read when the session starts, not when the config was
    /// resolved: a recorded `env` source with no environment now is the default.
    #[test]
    fn the_cap_environment_is_read_at_session_start() {
        let mut config = config_for_test(Path::new("/nonexistent"));
        config.field_sources.step_wall_clock_cap = StepWallClockCap {
            cap: Duration::from_secs(1),
            source: "env".to_string(),
        };
        let options = RunSessionOptions::default();
        assert_eq!(
            effective_cap_with(&config, &options, None).0,
            Duration::from_secs(900)
        );
        let environment = StepWallClockCap {
            cap: Duration::from_secs(2),
            source: "env".to_string(),
        };
        assert_eq!(
            effective_cap_with(&config, &options, Some(environment)).0,
            Duration::from_secs(2)
        );
        assert_eq!(
            effective_cap_with(
                &config,
                &options,
                Some(StepWallClockCap {
                    cap: Duration::from_secs(3),
                    source: "env".to_string(),
                })
            )
            .1,
            "env"
        );
    }

    /// A flag outranks the environment, and the environment outranks a preset.
    #[test]
    fn a_flag_beats_the_environment_and_the_environment_beats_a_preset() {
        let mut config = config_for_test(Path::new("/nonexistent"));
        config.field_sources.step_wall_clock_cap = StepWallClockCap {
            cap: Duration::from_secs(5),
            source: "preset:slow".to_string(),
        };
        let environment = StepWallClockCap {
            cap: Duration::from_secs(2),
            source: "env".to_string(),
        };
        let options = RunSessionOptions {
            step_wall_clock_cap: Some(Duration::from_secs(1)),
            ..RunSessionOptions::default()
        };
        assert_eq!(
            effective_cap_with(&config, &options, Some(environment.clone())).0,
            Duration::from_secs(1)
        );
        assert_eq!(
            effective_cap_with(&config, &RunSessionOptions::default(), Some(environment)).0,
            Duration::from_secs(2)
        );
        assert_eq!(
            effective_cap_with(&config, &RunSessionOptions::default(), None).0,
            Duration::from_secs(5)
        );
    }

    fn target(name: &str, sealed: bool) -> TargetCopy {
        TargetCopy {
            target: name.to_string(),
            tool: format!("{name}-tool"),
            output_path: format!("out/{name}.json"),
            sealed,
            generation: 0,
            revision: format!("rev-{name}"),
            attempts_left: 1,
            touched: false,
            function: None,
        }
    }

    fn boundary(stages: &[(&str, &str, bool)]) -> StageBoundaryCopy {
        StageBoundaryCopy {
            stages: stages
                .iter()
                .map(|(id, target_name, sealed)| StageCopy {
                    id: (*id).to_string(),
                    depends_on: Default::default(),
                    targets: vec![target(target_name, *sealed)],
                })
                .collect(),
            run_attempts_left: 1,
        }
    }

    /// The ledger copy is the authority: an independent later stage sealed
    /// first does not become the current stage, and an invalidation reopens it.
    #[test]
    fn the_ledger_copy_moves_the_current_stage_both_ways() {
        let mut stages = three_stages();
        apply_copy(
            &mut stages,
            &boundary(&[
                ("upper", "a", false),
                ("middle", "b", false),
                ("third", "c", true),
            ]),
        );
        assert_eq!(first_open(&stages), 0);
        assert!(stages[2].complete);

        apply_copy(
            &mut stages,
            &boundary(&[
                ("upper", "a", true),
                ("middle", "b", true),
                ("third", "c", false),
            ]),
        );
        assert_eq!(first_open(&stages), 2, "the invalidation reopens third");
        assert!(!stages[2].complete);
    }
}
