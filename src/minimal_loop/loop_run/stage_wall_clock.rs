//! The step wall clock measured per structured stage (Issue #1195).
//!
//! A run with structured stages gets one cap per stage: the clock restarts when
//! every target of a stage is sealed. A run without a stage keeps the single cap
//! measured from the session start, and its event is unchanged. The whole run is
//! also bounded by `cap * stage count`, so a boundary reset cannot make it
//! unbounded. The default and the existing environment name are untouched.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::context::RunSessionOptions;
use crate::config::{Config, StepWallClockCap};
use crate::planner::structured_stages::StageNote;
use crate::planner::structured_stages::contract::StageRunFacts;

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

/// One declared stage: its ID, its target IDs, and what this session sealed.
#[derive(Debug, Clone)]
struct ClockStage {
    id: String,
    targets: Vec<String>,
    sealed: BTreeSet<String>,
    complete: bool,
}

/// The clock for one session. It reads the declared stage set once and advances
/// on the stage progress the loop already receives.
pub(crate) struct StageWallClock {
    cap: Duration,
    source: String,
    stages: Option<Vec<ClockStage>>,
    run_started: Instant,
    stage_started: Instant,
    current_stage: usize,
    exhausted: Option<ClockBound>,
    exhausted_stage: usize,
}

impl StageWallClock {
    pub(crate) fn start(config: &Config, options: &RunSessionOptions, now: Instant) -> Self {
        let (cap, source) = effective_cap(config, options);
        Self {
            cap,
            source,
            stages: declared_stages(config),
            run_started: now,
            stage_started: now,
            current_stage: 0,
            exhausted: None,
            exhausted_stage: 0,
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
            run_started: now,
            stage_started: now,
            current_stage: 0,
            exhausted: None,
            exhausted_stage: 0,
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

    pub(crate) fn cap(&self) -> Duration {
        self.cap
    }

    /// Takes in what the tool batch's stage calls did. A stage that just sealed
    /// is a boundary: the next stage's clock starts there, unless this stage
    /// already spent its allowance (or the run spent its whole bound), which is
    /// remembered as the reason to stop.
    pub(crate) fn observe_stage_notes(&mut self, notes: &[StageNote], now: Instant) {
        let (newly_complete, count, next) = {
            let Some(stages) = self.stages.as_mut() else {
                return;
            };
            for note in notes.iter().filter(|note| note.progress) {
                if let Some(stage) = stages
                    .iter_mut()
                    .find(|stage| stage.id == note.target.stage)
                {
                    stage.sealed.insert(note.target.target.clone());
                }
            }
            let mut newly_complete = false;
            for stage in stages.iter_mut() {
                let complete = !stage.complete
                    && !stage.targets.is_empty()
                    && stage
                        .targets
                        .iter()
                        .all(|target| stage.sealed.contains(target));
                if complete {
                    stage.complete = true;
                    newly_complete = true;
                }
            }
            let count = stages.len().max(1);
            let next = stages
                .iter()
                .position(|stage| !stage.complete)
                .unwrap_or(stages.len() - 1);
            (newly_complete, count, next)
        };
        if !newly_complete {
            return;
        }
        if now.duration_since(self.stage_started) >= self.cap {
            self.exhausted = Some(ClockBound::PerStage);
            self.exhausted_stage = self.current_stage;
            return;
        }
        if now.duration_since(self.run_started) >= self.cap.saturating_mul(count as u32) {
            self.exhausted = Some(ClockBound::Run);
            self.exhausted_stage = self.current_stage;
            return;
        }
        self.stage_started = now;
        self.current_stage = next;
    }

    /// Adds the effective cap, its source, and the stage to a
    /// `step_wall_clock_exhausted` record. A run with no structured stage adds
    /// nothing, so its record stays byte-identical.
    pub(crate) fn extend_event(&self, now: Instant, bound: ClockBound, event: &mut Value) {
        let Some(stages) = self.stages.as_ref() else {
            return;
        };
        let stage_index = if self.exhausted.is_some() {
            self.exhausted_stage
        } else {
            self.current_stage
        };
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

    fn stage_count(&self) -> usize {
        self.stages.as_ref().map_or(1, |stages| stages.len().max(1))
    }
}

fn effective_cap(config: &Config, options: &RunSessionOptions) -> (Duration, String) {
    if let Some(cap) = options.step_wall_clock_cap {
        return (cap, "override".to_string());
    }
    let resolved = &config.field_sources.step_wall_clock_cap;
    if resolved.source != "default" {
        return (resolved.cap, resolved.source.clone());
    }
    StepWallClockCap::from_environment()
        .map(|environment| (environment.cap, environment.source))
        .unwrap_or_else(|| (resolved.cap, resolved.source.clone()))
}

/// The declared stage set of this session, read once through the same admission
/// the session uses. Its contract lists the stages and their targets; nothing is
/// opened or written. A run whose profile may not hold stages is skipped.
fn declared_stages(config: &Config) -> Option<Vec<ClockStage>> {
    use crate::tools::profile_tools::selection;
    let _may_hold = selection::selection_that_may_hold_stages(&config.profile)?;
    let admitted =
        crate::tools::profile_tools::admit_selected(&config.workspace_root, &config.profile, None)
            .ok()??;
    let run = admitted.stage_run()?;
    let contract = run
        .judge_run(StageRunFacts::of_session(config), &config.state_dir)
        .ok()?;
    let stages = contract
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
        .collect::<Vec<_>>();
    (!stages.is_empty()).then_some(stages)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{ClockBound, ClockStage, StageWallClock};
    use crate::planner::structured_stages::StageNote;
    use crate::planner::structured_stages::contract::TargetKey;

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
        clock.observe_stage_notes(&[note("upper", "a")], start + Duration::from_millis(90));
        clock.observe_stage_notes(&[note("middle", "b")], start + Duration::from_millis(180));
        clock.observe_stage_notes(&[note("third", "c")], start + Duration::from_millis(270));
        assert_eq!(
            clock.verdict(start + Duration::from_millis(350)),
            Some(ClockBound::Run)
        );
    }
}
