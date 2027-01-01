//! The step wall clock measured per structured stage (Issue #1195).
//!
//! A run with structured stages gets one cap per stage: the clock follows the
//! host ledger's snapshot at each batch, so a session that starts mid-run, a
//! stage sealed out of order, and an upstream invalidation all move the current
//! stage where the ledger moved it. The run is bounded by `cap * stage count`.
//! A run without a stage keeps the single cap measured from the session start,
//! read at the same moment as before, and its event is unchanged.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use std::path::Path;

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
use crate::config::{Config, StepWallClockCap, cold_start};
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
    exhausted_elapsed: Option<Duration>,
    stage_sinks: BTreeMap<String, Vec<TimeSink>>,
    cold_start_deadline: Option<cold_start::StageDeadlineGuard>,
}

impl StageWallClock {
    pub(crate) fn start(config: &Config, options: &RunSessionOptions, now: Instant) -> Self {
        let (cap, source) = effective_cap(config, options);
        let (stages, sampler) = declared_stages(config);
        let current_stage = stages.as_ref().map_or(0, |stages| first_open(stages));
        let cold_start_deadline = config
            .field_sources
            .cold_start
            .enter_stage_deadline(now, cap);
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
            exhausted_elapsed: None,
            stage_sinks: BTreeMap::new(),
            cold_start_deadline,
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
            exhausted_elapsed: None,
            stage_sinks: BTreeMap::new(),
            cold_start_deadline: None,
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

    /// The smaller of the stage and run time left, using the same bounds as
    /// [`Self::verdict`].
    pub(crate) fn remaining(&self, now: Instant) -> Duration {
        if self.exhausted.is_some() {
            return Duration::ZERO;
        }
        let stage_remaining = self
            .cap
            .saturating_sub(now.duration_since(self.stage_started));
        let run_cap = self.cap.saturating_mul(self.stage_count() as u32);
        let run_remaining = run_cap.saturating_sub(now.duration_since(self.run_started));
        stage_remaining.min(run_remaining)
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
        if let Some(guard) = &self.cold_start_deadline
            && let Some(deadline) = now.checked_add(self.remaining(now))
        {
            guard.update(deadline);
        }
        let Some(bound) = self.verdict(now) else {
            return Ok(());
        };
        let dominant = self.dominant(bound, time_sinks);
        let mut event = json!({
            "event": "loop_stop",
            "reason": "step_wall_clock_exhausted",
            "elapsed_ms": self.elapsed_for(bound, now).as_millis(),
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

    pub(crate) fn stop_structured(
        &self,
        config: &Config,
        options: &RunSessionOptions,
        time_sinks: &[TimeSink],
    ) -> anyhow::Result<()> {
        self.stop_if_structured_exhausted(Instant::now(), config, options, time_sinks)
    }

    pub(crate) fn record_verify_sink(&mut self, started: Instant, time_sinks: &mut Vec<TimeSink>) {
        self.record_verify_sink_label("completion_contract", started, time_sinks);
    }

    pub(crate) fn record_verify_sink_label(
        &mut self,
        label: &str,
        started: Instant,
        time_sinks: &mut Vec<TimeSink>,
    ) {
        if self.stages.is_none() {
            return;
        }
        let stage = self.current_stage_id().map(str::to_string);
        let sink = TimeSink {
            kind: "verify",
            label: label.to_string(),
            duration_ms: started.elapsed().as_millis(),
        };
        self.record_sink(stage.as_deref(), sink.clone());
        if sink.duration_ms > 0 {
            time_sinks.push(sink);
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the short-circuit's own borrows plus the clock"
    )]
    pub(crate) fn short_circuit_step(
        &mut self,
        config: &Config,
        options: &RunSessionOptions,
        user_prompt: &str,
        required_paths: &[String],
        contract: Option<&crate::minimal_loop::completion::CompletionContract>,
        verify_attempts: &mut usize,
        at: super::state::StepShortCircuitAt,
        write_or_edit_seen: bool,
        implementation: &super::implementation_completion::ImplementationCompletion,
        changed_paths: &[String],
        time_sinks: &mut Vec<TimeSink>,
    ) -> anyhow::Result<Option<super::RunSessionOutcome>> {
        let started = Instant::now();
        let mut checked = false;
        let result = {
            let mut pre_success = || {
                checked = true;
                self.record_verify_sink_label("short_circuit", started, time_sinks);
                self.stop_structured(config, options, time_sinks)
            };
            super::short_circuit::maybe_short_circuit_satisfied_step_with_check(
                config,
                options,
                user_prompt,
                required_paths,
                contract,
                super::short_circuit::ShortCircuitContext {
                    verify_attempts,
                    at,
                    write_or_edit_seen,
                    implementation,
                    changed_paths,
                },
                &mut pre_success,
            )
        };
        if !checked {
            self.record_verify_sink_label("short_circuit", started, time_sinks);
            self.stop_structured(config, options, time_sinks)?;
        }
        result
    }

    pub(crate) fn run_verification<T>(
        &mut self,
        started: Instant,
        config: &Config,
        options: &RunSessionOptions,
        time_sinks: &mut Vec<TimeSink>,
        verify: impl FnOnce(Option<&mut dyn FnMut() -> anyhow::Result<()>>) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let mut checked = false;
        let result = {
            let mut pre_terminal = || {
                checked = true;
                self.record_verify_sink(started, time_sinks);
                self.stop_structured(config, options, time_sinks)
            };
            verify(Some(&mut pre_terminal))
        };
        if !checked {
            self.record_verify_sink(started, time_sinks);
            self.stop_structured(config, options, time_sinks)?;
        }
        result
    }

    pub(crate) fn has_stages(&self) -> bool {
        self.stages.is_some()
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
    /// stage clock restarts whenever the current stage (the first uncompleted)
    /// changes, even when the change reopens an earlier stage without a new
    /// seal; a later, independent stage sealing does not move it. A stage that
    /// finished past its allowance (or the run past its product bound) is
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
        let copy = self
            .sampler
            .as_ref()
            .and_then(|sampler| stage_boundary_copy(&sampler.run));
        self.apply_observed(copy.as_ref(), notes, now);
    }

    fn apply_observed(
        &mut self,
        copy: Option<&StageBoundaryCopy>,
        notes: &[StageNote],
        now: Instant,
    ) {
        let current_before = self.current_stage;
        let (current_after, count) = {
            let stages = self.stages.as_mut().expect("checked by the caller");
            match copy {
                Some(copy) => apply_copy(stages, copy),
                None => {
                    let _ = apply_notes(stages, notes);
                }
            }
            (first_open(stages), stages.len().max(1))
        };
        let stage_elapsed = now.duration_since(self.stage_started);
        let run_elapsed = now.duration_since(self.run_started);
        self.move_to_stage(current_after, now);
        if stage_elapsed >= self.cap {
            self.exhausted = Some(ClockBound::PerStage);
            self.exhausted_stage = current_before;
            self.exhausted_elapsed = Some(stage_elapsed);
        } else if run_elapsed >= self.cap.saturating_mul(count as u32) {
            self.exhausted = Some(ClockBound::Run);
            self.exhausted_stage = current_before;
            self.exhausted_elapsed = Some(stage_elapsed);
        }
    }

    fn move_to_stage(&mut self, current_after: usize, now: Instant) {
        let current_before_id = self
            .stages
            .as_ref()
            .and_then(|stages| stages.get(self.current_stage))
            .map(|stage| stage.id.clone());
        self.current_stage = current_after;
        let current_after_id = self
            .stages
            .as_ref()
            .and_then(|stages| stages.get(current_after))
            .map(|stage| stage.id.clone());
        if current_after_id != current_before_id {
            self.stage_started = now;
        }
    }

    #[cfg(test)]
    fn observe_copy_for_test(&mut self, copy: &StageBoundaryCopy, now: Instant) {
        self.apply_observed(Some(copy), &[], now);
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
            "stage_elapsed_ms": self.elapsed_for(bound, now).as_millis(),
        });
        if let (Some(object), Some(fields)) = (event.as_object_mut(), fields.as_object()) {
            object.extend(fields.clone());
        }
    }

    fn elapsed_for(&self, _bound: ClockBound, now: Instant) -> Duration {
        if let Some(elapsed) = self.exhausted_elapsed {
            return elapsed;
        }
        self.elapsed(now)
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
        return config
            .field_sources
            .step_wall_clock_preset
            .as_ref()
            .map(|preset| (preset.cap, preset.source.clone()))
            .unwrap_or_else(|| (StepWallClockCap::default().cap, "default".to_string()));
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
    let initial = stage_boundary_copy(&run).or_else(|| {
        if config.resume.is_some() && !config.fresh_session {
            crate::planner::structured_stages::saved_stage_boundary_copy(
                &contract,
                &run,
                &config.state_dir,
                &config.workspace_root,
                &config.profile,
            )
        } else {
            None
        }
    });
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

#[allow(clippy::too_many_arguments, reason = "same borrows plus enforcement")]
pub(crate) fn verify_completion_contract_with_enforcement(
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
    run_profile: &str,
    options: &RunSessionOptions,
    declared: Option<&[String]>,
    mut pre_terminal: Option<&mut dyn FnMut() -> anyhow::Result<()>>,
) -> anyhow::Result<ContractVerificationOutcome> {
    *verify_attempts += 1;
    let (report, build_verifier_lifecycles, declared_results) =
        crate::minimal_loop::declared_verify::verify_contract(
            contract,
            root,
            goal,
            setup_authority,
            offline,
            declared,
            run_profile,
        );
    let build_verifier_observations = build_verifier_lifecycles
        .iter()
        .map(|lifecycle| lifecycle.final_observation().clone())
        .collect::<Vec<_>>();
    let runtime_acceptance = contract.runtime_acceptance_report_for_run(root, run_profile);
    let ok = report.is_pass();
    if !ok && *verify_attempts == 1 {
        crate::minimal_loop::evidence::run_attribution::warn_already_satisfied(
            &runtime_acceptance.diagnostics,
        );
    }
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
    eval_events::emit(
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
        eval_events::emit(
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
    crate::minimal_loop::declared_verify::record_attempt(
        eval_events_path,
        root,
        &declared_results,
        ok,
    );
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
        eval_events::emit(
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
        if let Some(check) = pre_terminal.as_mut() {
            (*check)()?;
        }
        eval_events::emit(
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
        eval_events::emit(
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
        if let Some(check) = pre_terminal {
            check()?;
        }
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
        eval_events::emit(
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

    /// The split path is pinned here: `runtime_bash_effects.rs` holds no tests.
    fn run_split_call(root: &Path, command: &str, limit_secs: u64) -> String {
        run_split_call_in_step(root, command, limit_secs, Duration::MAX)
    }

    fn run_split_call_in_step(
        root: &Path,
        command: &str,
        limit_secs: u64,
        step_remaining: Duration,
    ) -> String {
        use crate::minimal_loop::dependency_setup::NodeDependencySetupAuthority;
        use crate::planner::verify::normalize_runtime_bash_command_for_boundary;
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let plan = normalize_runtime_bash_command_for_boundary(command, root).unwrap();
        assert!(plan.segments.len() > 1, "{plan:?}");
        crate::config::bash_timeout::install_for_test(limit_secs);
        let result = super::super::runtime_bash_effects::execute_split_runtime_bash(
            &plan.segments,
            root,
            "generic",
            NodeDependencySetupAuthority::None,
            true,
            None,
            step_remaining,
            || false,
            || false,
        );
        crate::config::bash_timeout::install_for_test(180);
        result.expect_err("the call passes its limit").to_string()
    }

    #[test]
    fn all_parts_of_one_split_call_share_one_deadline() {
        let root = tempfile::tempdir().unwrap();
        // Each part alone is within the limit of 3 s; together they are not.
        let message = run_split_call(root.path(), "sleep 2 && sleep 2", 3);
        assert!(
            message.contains("command timed out after 3000 ms (configured limit)"),
            "{message}"
        );
    }

    #[test]
    fn a_split_call_stops_at_the_time_left_for_the_step() {
        let root = tempfile::tempdir().unwrap();
        let second = Duration::from_secs(1);
        let message = run_split_call_in_step(root.path(), "sleep 5 && sleep 5", 60, second);
        assert!(
            message.contains("command timed out after 1000 ms (time left for the step)"),
            "{message}"
        );
    }

    #[test]
    fn no_part_of_a_split_call_starts_after_the_deadline() {
        // Starting a process in a directory that is not there fails, so a
        // timeout here means that none was started.
        let root = tempfile::tempdir().unwrap();
        let message = run_split_call(&root.path().join("gone"), "true && true", 0);
        assert!(message.starts_with("command_timeout: true\n"), "{message}");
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

    /// A run bound at a stage switch keeps the elapsed of the stage the record
    /// names, not the reset clock of the new current stage.
    #[test]
    fn a_run_bound_at_a_stage_switch_keeps_the_stage_elapsed() {
        let start = Instant::now();
        let now = start + Duration::from_millis(13618);
        let mut clock = StageWallClock::for_test(
            Duration::from_millis(3800),
            "env",
            Some(three_stages()),
            start,
        );
        clock.current_stage = 1;
        clock.stage_started = now - Duration::from_millis(2890);
        clock.observe_copy_for_test(
            &boundary(&[
                ("upper", "a", true),
                ("middle", "b", true),
                ("third", "c", false),
            ]),
            now,
        );
        assert_eq!(clock.exhausted, Some(ClockBound::Run));
        assert_eq!(clock.exhausted_stage, 1);
        let elapsed = clock.elapsed_for(ClockBound::Run, now);
        assert_eq!(elapsed, Duration::from_millis(2890));
        let mut event = serde_json::json!({
            "event": "loop_stop",
            "elapsed_ms": elapsed.as_millis(),
        });
        clock.extend_event(now, ClockBound::Run, &mut event);
        assert_eq!(event["bound"], "run");
        assert_eq!(event["stage"], "middle");
        assert_eq!(event["stage_index"], 2);
        assert_eq!(event["elapsed_ms"], 2890);
        assert_eq!(event["stage_elapsed_ms"], 2890);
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
        config.field_sources.step_wall_clock_preset = Some(StepWallClockCap {
            cap: Duration::from_secs(5),
            source: "preset:slow".to_string(),
        });
        assert_eq!(
            effective_cap_with(&config, &options, None),
            (Duration::from_secs(5), "preset:slow".to_string())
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

    /// A reopened earlier stage becomes current without a new seal; the stage
    /// clock switches to it instead of inheriting the previous stage's elapsed.
    #[test]
    fn a_reopened_stage_switches_the_stage_clock_without_a_new_seal() {
        let start = Instant::now();
        let mut clock =
            StageWallClock::for_test(Duration::from_secs(30), "test", Some(three_stages()), start);
        clock.observe_copy_for_test(
            &boundary(&[
                ("upper", "a", true),
                ("middle", "b", true),
                ("third", "c", true),
            ]),
            start,
        );
        let now = start + Duration::from_secs(5);
        assert_eq!(clock.elapsed(now), Duration::from_secs(5));
        clock.observe_copy_for_test(
            &boundary(&[
                ("upper", "a", true),
                ("middle", "b", false),
                ("third", "c", true),
            ]),
            now,
        );
        assert_eq!(clock.current_stage_id(), Some("middle"));
        assert_eq!(clock.elapsed(now), Duration::ZERO);
    }
}

#[cfg(test)]
mod issue1634_tests {
    /// The step capability check reads the program of the run's profile.
    #[test]
    fn step_capability_check_reads_the_program_of_the_run_profile() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::write(
            dir.path().join("src/app/page.tsx"),
            "export default function Page() {\n  return <main>hello</main>;\n}\n",
        )
        .unwrap();
        let events = dir.path().join("events.jsonl");
        let gate = super::super::StepCapabilityGate {
            required_capabilities: vec!["user_input_or_action".to_string()],
            required_evidence: vec!["implementation_artifact".to_string()],
        };
        let missing_implementation = || {
            let _ = gate.maybe_feedback(dir.path(), Some(&events), &[], "python-cli");
            let text = std::fs::read_to_string(&events).unwrap();
            let event: serde_json::Value =
                serde_json::from_str(text.lines().last().unwrap()).unwrap();
            assert_eq!(event["event"], "step_capability_evidence_check", "{event}");
            event["missing_evidence"]
                .as_array()
                .unwrap()
                .contains(&"implementation_artifact".into())
        };

        assert!(missing_implementation());
        std::fs::write(dir.path().join("main.py"), "print('ready')\n").unwrap();
        assert!(!missing_implementation());
    }
}
