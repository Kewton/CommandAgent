//! Experimental opt-in execution-session policy at structured stage boundaries
//! (Issue #1169).
//!
//! `COMMANDAGENT_STAGE_SESSION_POLICY` selects whether a structured-stages run
//! keeps every stage's tool calls in one execution session or starts a fresh
//! one at a stage boundary. Unset, empty, or `shared` keeps the current
//! single-session behavior identical. `fresh_per_stage` resets the session
//! after all targets of an upstream stage are `sealed` and an unmet stage
//! remains. A reset never touches the ledger: attempts, generations, seals,
//! refusals, holds, the wall clock, and G5's wallet all go on.
//!
//! The value is read at the run entry points, before the first provider call,
//! and at each boundary. Any other value or invalid UTF-8 fails configuration
//! resolution with one fixed message that never echoes the input.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};

use anyhow::{Result, bail};

#[cfg(not(test))]
const STAGE_SESSION_POLICY_ENV: &str = "COMMANDAGENT_STAGE_SESSION_POLICY";

const INVALID_POLICY_MESSAGE: &str = "invalid COMMANDAGENT_STAGE_SESSION_POLICY: expected unset, empty, `shared`, or `fresh_per_stage`";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StageSessionPolicy {
    Shared,
    FreshPerStage,
}

/// Resolves the configured policy, failing honestly on an invalid value.
pub(crate) fn resolve_from_env() -> Result<StageSessionPolicy> {
    parse(read_env().as_deref())
}

/// Parses one raw value. The error text never contains the value.
pub(crate) fn parse(value: Option<&OsStr>) -> Result<StageSessionPolicy> {
    let Some(value) = value else {
        return Ok(StageSessionPolicy::Shared);
    };
    let Some(text) = value.to_str() else {
        bail!(INVALID_POLICY_MESSAGE);
    };
    match text {
        "" | "shared" => Ok(StageSessionPolicy::Shared),
        "fresh_per_stage" => Ok(StageSessionPolicy::FreshPerStage),
        _ => bail!(INVALID_POLICY_MESSAGE),
    }
}

/// A read-only copy of one session's stages, taken after a tool batch from the host ledger
/// (`super::stage_boundary_copy`). Only opaque IDs, paths, revisions, and counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StageBoundaryCopy {
    pub(crate) stages: Vec<StageCopy>,
    /// The run's attempts left (G4's per-run limit).
    pub(crate) run_attempts_left: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StageCopy {
    pub(crate) id: String,
    pub(crate) depends_on: BTreeSet<String>,
    pub(crate) targets: Vec<TargetCopy>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TargetCopy {
    pub(crate) target: String,
    pub(crate) tool: String,
    pub(crate) output_path: String,
    pub(crate) sealed: bool,
    pub(crate) generation: u64,
    pub(crate) revision: String,
    pub(crate) attempts_left: u32,
    /// Whether this session's calls named the target (`StageRun`'s touched set).
    pub(crate) touched: bool,
    /// The function name the model calls the target's tool by.
    pub(crate) function: Option<String>,
}

impl StageCopy {
    fn sealed(&self) -> bool {
        !self.targets.is_empty() && self.targets.iter().all(|target| target.sealed)
    }

    /// The stage's targets and their generations, the part an edge is judged on.
    fn seal(&self) -> Vec<(String, u64)> {
        self.targets
            .iter()
            .map(|target| (target.target.clone(), target.generation))
            .collect()
    }
}

/// A boundary the tracker took: the stages that newly sealed (or whose sealed generation moved)
/// and how many targets are still unmet. The event's numbers and IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StageBoundaryCrossed {
    pub(crate) stage_ids: Vec<String>,
    pub(crate) remaining_target_count: usize,
}

/// The edge-triggered boundary of a `fresh_per_stage` session. Its base is the ledger as the
/// session first saw it: taken at the session's start when the ledger is already held, or else at
/// the first copy, where a sealed stage none of whose targets this session called is one it
/// inherited. That first look never resets. After it, a stage fully sealed with targets or
/// generations the base did not have, while a target is still unmet, is one boundary, and the base
/// moves to that state. A `resubmit`, `stale`, `not_ready`, another target of the same stage, a
/// `Read` turn, an inherited seal, or a repeated look at the same seal fires nothing.
#[derive(Debug, Default)]
pub(crate) struct StageBoundaryTracker {
    at_last_reset: Option<BTreeMap<String, Vec<(String, u64)>>>,
}

fn sealed_stages(copy: &StageBoundaryCopy) -> BTreeMap<String, Vec<(String, u64)>> {
    copy.stages
        .iter()
        .filter(|stage| stage.sealed())
        .map(|stage| (stage.id.clone(), stage.seal()))
        .collect()
}

impl StageBoundaryTracker {
    /// A tracker whose base is the ledger as the session starts.
    pub(crate) fn based_on(copy: &StageBoundaryCopy) -> Self {
        Self {
            at_last_reset: Some(sealed_stages(copy)),
        }
    }

    pub(crate) fn observe(&mut self, copy: &StageBoundaryCopy) -> Option<StageBoundaryCrossed> {
        let sealed_now = sealed_stages(copy);
        let base = self.at_last_reset.get_or_insert_with(|| {
            copy.stages
                .iter()
                .filter(|stage| stage.sealed() && !stage.targets.iter().any(|t| t.touched))
                .map(|stage| (stage.id.clone(), stage.seal()))
                .collect()
        });
        let moved = sealed_now
            .iter()
            .filter(|(id, seal)| base.get(*id) != Some(*seal))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        let remaining_target_count = copy
            .stages
            .iter()
            .flat_map(|stage| &stage.targets)
            .filter(|target| !target.sealed)
            .count();
        if moved.is_empty() || remaining_target_count == 0 {
            return None;
        }
        self.at_last_reset = Some(sealed_now);
        Some(StageBoundaryCrossed {
            stage_ids: moved,
            remaining_target_count,
        })
    }
}

/// The one user message a reset seeds: the original request, then from the ledger copy alone the
/// fully sealed stages' targets with their adopted output paths, then the ready stages' unmet
/// targets with the function to call, tool ID, output path, `expected_revision`, and attempts
/// left, then the boundary batch's answers the model has not read (`unread`). No replayed call
/// or tool record, model statement, `arguments/` body, or secret.
pub(crate) fn render_handoff(
    prompt: &str,
    copy: &StageBoundaryCopy,
    unread: &[(String, String)],
) -> String {
    let sealed = copy
        .stages
        .iter()
        .filter(|stage| stage.sealed())
        .map(|stage| stage.id.as_str())
        .collect::<BTreeSet<_>>();
    let mut text = prompt.to_string();
    text.push_str(
        "\n\n[Stage handoff from the host ledger: earlier stages' conversation was reset]\n",
    );
    text.push_str("Sealed stages (target: output path):\n");
    let mut any = false;
    for stage in copy.stages.iter().filter(|stage| stage.sealed()) {
        for target in &stage.targets {
            any = true;
            text.push_str(&format!(
                "- {}/{}: {}\n",
                stage.id, target.target, target.output_path
            ));
        }
    }
    if !any {
        text.push_str("- none\n");
    }
    text.push_str(
        "Ready stages (target: function to call, tool id, output path, expected_revision, attempts left):\n",
    );
    let mut any = false;
    for stage in copy.stages.iter().filter(|stage| {
        !stage.sealed()
            && stage
                .depends_on
                .iter()
                .all(|id| sealed.contains(id.as_str()))
    }) {
        for target in stage.targets.iter().filter(|target| !target.sealed) {
            any = true;
            text.push_str(&format!(
                "- {}/{}: function {}, tool id {}, output {}, expected_revision {}, {} attempt(s) left\n",
                stage.id,
                target.target,
                target.function.as_deref().unwrap_or("unknown"),
                target.tool,
                target.output_path,
                target.revision,
                target.attempts_left
            ));
        }
    }
    if !any {
        text.push_str("- none\n");
    }
    text.push_str(&format!("Run attempts left: {}\n", copy.run_attempts_left));
    if !unread.is_empty() {
        text.push_str("Answers to your last calls that you have not read yet:\n");
        for (name, content) in unread {
            text.push_str(&format!("--- {name}\n{content}\n"));
        }
    }
    text
}

/// The answers of the boundary batch a reset keeps for the model (Issue #1169): every tool
/// answer after the batch's assistant call, except a stage tool's, whose receipt the handoff
/// already holds. Returned as `(tool name, answer)`; the call and its raw record are not kept.
pub(crate) fn unread_answers(
    messages: &[crate::state::ConversationMessage],
    copy: &StageBoundaryCopy,
) -> Vec<(String, String)> {
    let stage_functions = copy
        .stages
        .iter()
        .flat_map(|stage| &stage.targets)
        .filter_map(|target| target.function.as_deref())
        .collect::<BTreeSet<_>>();
    let Some(at) = messages
        .iter()
        .rposition(|message| message.role == "assistant" && !message.tool_calls.is_empty())
    else {
        return Vec::new();
    };
    messages[at + 1..]
        .iter()
        .filter(|message| message.role == "tool")
        .filter_map(|message| {
            let name = message.name.as_deref().unwrap_or("tool");
            (!stage_functions.contains(name)).then(|| (name.to_string(), message.content.clone()))
        })
        .collect()
}

#[cfg(not(test))]
fn read_env() -> Option<OsString> {
    std::env::var_os(STAGE_SESSION_POLICY_ENV)
}

#[cfg(test)]
thread_local! {
    /// Unit tests set the value per thread so a parallel test never sees it.
    static TEST_ENV: std::cell::RefCell<Option<OsString>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn read_env() -> Option<OsString> {
    TEST_ENV.with(|value| value.borrow().clone())
}

#[cfg(test)]
pub(crate) fn set_thread_policy_env(value: Option<&str>) {
    TEST_ENV.with(|cell| *cell.borrow_mut() = value.map(OsString::from));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(value: Option<&str>) -> StageSessionPolicy {
        parse(value.map(OsStr::new)).unwrap()
    }

    fn target(name: &str, sealed: bool, generation: u64) -> TargetCopy {
        TargetCopy {
            target: name.to_string(),
            tool: format!("{name}-tool"),
            output_path: format!("out/{name}.json"),
            sealed,
            generation,
            revision: format!("rev-{name}-{generation}"),
            attempts_left: 3,
            // A sealed target here is one this session sealed; `inherited` turns that off.
            touched: sealed,
            function: Some(format!("Propose{name}")),
        }
    }

    /// The same copy as a session that called none of its targets sees it.
    fn inherited(mut copy: StageBoundaryCopy) -> StageBoundaryCopy {
        for target in copy.stages.iter_mut().flat_map(|stage| &mut stage.targets) {
            target.touched = false;
        }
        copy
    }

    fn stage(id: &str, depends_on: &[&str], targets: Vec<TargetCopy>) -> StageCopy {
        StageCopy {
            id: id.to_string(),
            depends_on: depends_on.iter().map(|id| id.to_string()).collect(),
            targets,
        }
    }

    /// Three stages: `upper` (two targets), `middle` after it, `lower` after `middle`.
    fn copy(upper: [(bool, u64); 2], middle: (bool, u64), lower: (bool, u64)) -> StageBoundaryCopy {
        StageBoundaryCopy {
            stages: vec![
                stage(
                    "upper",
                    &[],
                    vec![
                        target("a", upper[0].0, upper[0].1),
                        target("b", upper[1].0, upper[1].1),
                    ],
                ),
                stage("middle", &["upper"], vec![target("m", middle.0, middle.1)]),
                stage("lower", &["middle"], vec![target("l", lower.0, lower.1)]),
            ],
            run_attempts_left: 9,
        }
    }

    #[test]
    fn a_boundary_fires_once_when_a_whole_stage_seals_and_an_unmet_stage_remains() {
        let mut tracker = StageBoundaryTracker::default();
        // Nothing sealed, then one target of two: the same stage, no boundary.
        assert_eq!(
            tracker.observe(&copy([(false, 0), (false, 0)], (false, 0), (false, 0))),
            None
        );
        assert_eq!(
            tracker.observe(&copy([(true, 0), (false, 0)], (false, 0), (false, 0))),
            None
        );
        // The whole stage: one boundary, naming it, with two targets left.
        assert_eq!(
            tracker.observe(&copy([(true, 0), (true, 0)], (false, 0), (false, 0))),
            Some(StageBoundaryCrossed {
                stage_ids: vec!["upper".to_string()],
                remaining_target_count: 2,
            })
        );
        // The same seal seen again (a `Read` turn, a `not_ready`, a `resubmit` below): nothing.
        for _ in 0..3 {
            assert_eq!(
                tracker.observe(&copy([(true, 0), (true, 0)], (false, 0), (false, 0))),
                None
            );
        }
        // The next stage seals: one more boundary, for it alone.
        assert_eq!(
            tracker.observe(&copy([(true, 0), (true, 0)], (true, 0), (false, 0))),
            Some(StageBoundaryCrossed {
                stage_ids: vec!["middle".to_string()],
                remaining_target_count: 1,
            })
        );
        // The last stage seals: nothing is left, so no reset.
        assert_eq!(
            tracker.observe(&copy([(true, 0), (true, 0)], (true, 0), (true, 0))),
            None
        );
    }

    #[test]
    fn an_invalidation_fires_only_when_the_stage_seals_again_on_a_new_generation() {
        let mut tracker = StageBoundaryTracker::default();
        assert!(
            tracker
                .observe(&copy([(true, 0), (true, 0)], (false, 0), (false, 0)))
                .is_some()
        );
        // Invalidated: not sealed now. No boundary while it is open, however often it is seen.
        for _ in 0..3 {
            assert_eq!(
                tracker.observe(&copy([(false, 1), (true, 0)], (false, 0), (false, 0))),
                None
            );
        }
        // Sealed again on the next generation: one boundary, then none for the same seal.
        assert!(
            tracker
                .observe(&copy([(true, 1), (true, 0)], (false, 0), (false, 0)))
                .is_some()
        );
        assert_eq!(
            tracker.observe(&copy([(true, 1), (true, 0)], (false, 0), (false, 0))),
            None
        );
    }

    /// Review of #1169, finding 2: a session over a ledger whose upper stage another session
    /// sealed does not reset on its first look (a `Read`), only when it seals a stage itself.
    #[test]
    fn an_inherited_seal_is_the_base_and_never_a_boundary() {
        // The first copy is the base: nothing this session called is sealed.
        let mut tracker = StageBoundaryTracker::default();
        let start = inherited(copy([(true, 0), (true, 0)], (false, 0), (false, 0)));
        for _ in 0..3 {
            assert_eq!(tracker.observe(&start), None);
        }
        let mut sealed_here = inherited(copy([(true, 0), (true, 0)], (true, 0), (false, 0)));
        sealed_here.stages[1].targets[0].touched = true;
        assert_eq!(
            tracker.observe(&sealed_here),
            Some(StageBoundaryCrossed {
                stage_ids: vec!["middle".to_string()],
                remaining_target_count: 1,
            })
        );

        // Based at the session's start: the same.
        let mut tracker = StageBoundaryTracker::based_on(&start);
        assert_eq!(tracker.observe(&start), None);
        assert_eq!(
            tracker
                .observe(&inherited(copy(
                    [(true, 0), (true, 0)],
                    (true, 0),
                    (false, 0)
                )))
                .map(|crossed| crossed.stage_ids),
            Some(vec!["middle".to_string()])
        );
    }

    #[test]
    fn a_run_without_a_stage_never_fires() {
        let mut tracker = StageBoundaryTracker::default();
        assert_eq!(tracker.observe(&StageBoundaryCopy::default()), None);
    }

    #[test]
    fn the_handoff_holds_the_prompt_the_sealed_outputs_and_the_ready_targets_only() {
        let text = render_handoff(
            "Submit every stage.",
            &copy([(true, 0), (true, 0)], (false, 2), (false, 0)),
            &[],
        );
        assert!(text.starts_with("Submit every stage.\n"), "{text}");
        assert!(text.contains("- upper/a: out/a.json\n"), "{text}");
        assert!(text.contains("- upper/b: out/b.json\n"), "{text}");
        assert!(
            text.contains(
                "- middle/m: function Proposem, tool id m-tool, output out/m.json, expected_revision rev-m-2, 3 attempt(s) left\n"
            ),
            "{text}"
        );
        // `lower` waits on `middle`: it is not ready, so it is not offered.
        assert!(!text.contains("lower/l"), "{text}");
        assert!(text.ends_with("Run attempts left: 9\n"), "{text}");
    }

    #[test]
    fn unset_empty_and_shared_keep_the_current_single_session() {
        assert_eq!(parse(None).unwrap(), StageSessionPolicy::Shared);
        assert_eq!(policy(Some("")), StageSessionPolicy::Shared);
        assert_eq!(policy(Some("shared")), StageSessionPolicy::Shared);
    }

    #[test]
    fn fresh_per_stage_parses_to_its_typed_form() {
        assert_eq!(
            policy(Some("fresh_per_stage")),
            StageSessionPolicy::FreshPerStage
        );
    }

    #[test]
    fn invalid_values_are_rejected_with_a_fixed_message_that_hides_the_input() {
        for value in [
            "fresh",
            "FRESH_PER_STAGE",
            "fresh_per_stage ",
            " fresh_per_stage",
            "per_stage",
            "shared,fresh_per_stage",
            "fresh_per_phase",
        ] {
            let error = parse(Some(OsStr::new(value))).unwrap_err().to_string();
            assert_eq!(error, INVALID_POLICY_MESSAGE, "{value}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn invalid_utf8_is_rejected_without_echoing_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let error = parse(Some(OsStr::from_bytes(b"\xff\xfe"))).unwrap_err();
        assert_eq!(error.to_string(), INVALID_POLICY_MESSAGE);
    }

    #[test]
    fn resolve_from_env_reads_the_thread_value_exactly() {
        set_thread_policy_env(None);
        assert_eq!(resolve_from_env().unwrap(), StageSessionPolicy::Shared);
        set_thread_policy_env(Some("fresh_per_stage"));
        assert_eq!(
            resolve_from_env().unwrap(),
            StageSessionPolicy::FreshPerStage
        );
        set_thread_policy_env(Some("bogus"));
        assert_eq!(
            resolve_from_env().unwrap_err().to_string(),
            INVALID_POLICY_MESSAGE
        );
        set_thread_policy_env(None);
    }
}
