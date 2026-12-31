use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::Error;
use serde_json::json;

use crate::eval_events;
use crate::tools::bash::StructuralRefusal;

/// Issue #1238: a fixed per-run cap on structural `dangerous command blocked`
/// refusals. The cap is not configurable and is not reset by any other tool
/// success, so renaming the command cannot buy a longer allowance than a single
/// run of three.
pub(super) const DANGEROUS_COMMAND_RUN_LIMIT: usize = 3;

/// Issue #1662: environment-listing refusals in a row, with no successful tool
/// call between them, that end the run. It does not follow the configurable
/// repeat limit.
pub(super) const ENVIRONMENT_LISTING_STREAK_LIMIT: usize = 3;

/// Issue #1662: environment-listing refusals that end the run whatever succeeded
/// in between.
pub(super) const ENVIRONMENT_LISTING_RUN_LIMIT: usize = 8;

/// The `error_kind` of a refusal whose only reason is an environment listing.
pub(super) const ENVIRONMENT_LISTING_KIND: &str = "environment_listing";

thread_local! {
    /// Issue #1238: the counter of the planner run currently executing on this
    /// thread. The outermost planner entry installs it with `enter`, so every
    /// phase, step, and repair inside the run shares one total even though
    /// their session options are built independently and cannot carry it. With no scope (a direct prompt, or a unit test) a session gets a
    /// fresh counter of its own.
    static PLAN_RUN_SCOPE: RefCell<Option<DangerousCommandRunLimit>> = const { RefCell::new(None) };

    // Issue #1662: the class travels beside the calls the loop makes, which do
    // not take it. Each is set immediately before it is read, on one thread:
    // the verifier's judgement of a step command, the judgement of the decision
    // the loop is about to record, and the class of the refusal just recorded.
    static VERIFIER_CLASS: Cell<Option<StructuralRefusal>> = const { Cell::new(None) };
    static PREJUDGED_CLASS: Cell<StructuralRefusal> =
        const { Cell::new(StructuralRefusal::Dangerous) };
    static RECORDED_CLASS: Cell<StructuralRefusal> =
        const { Cell::new(StructuralRefusal::Dangerous) };
}

/// The verifier's judgement behind the last `verifier_refused_structurally`.
pub(super) fn verifier_class() -> Option<StructuralRefusal> {
    VERIFIER_CLASS.get()
}

/// The class of the step command the loop is about to record as refused.
pub(super) fn note_prejudged_class(class: StructuralRefusal) {
    PREJUDGED_CLASS.set(class);
}

/// Issue #1238: the counter this session must count against. Inside a plan-run
/// scope it is the scope's shared handle; otherwise it is a new one.
pub(super) fn current_handle() -> DangerousCommandRunLimit {
    PLAN_RUN_SCOPE
        .with(|scope| scope.borrow().clone())
        .unwrap_or_default()
}

/// Issue #1238: hold the planner run's counter. The outermost guard creates it
/// and an inner one (a StepPlan inside an UltraPlan) joins it. Dropping restores
/// the previous scope, so unwinding leaves it clean.
pub(crate) struct PlanRunScopeGuard {
    previous: Option<DangerousCommandRunLimit>,
}

impl PlanRunScopeGuard {
    pub(crate) fn enter() -> Self {
        let handle = current_handle();
        let previous = PLAN_RUN_SCOPE.with(|scope| scope.replace(Some(handle)));
        Self { previous }
    }
}

impl Drop for PlanRunScopeGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        PLAN_RUN_SCOPE.with(|scope| *scope.borrow_mut() = previous);
    }
}

#[derive(Debug, Default)]
struct DangerousCommandRunState {
    total: usize,
    listing_total: usize,
    listing_streak: usize,
    stopped: bool,
}

/// Issue #1238: whether either limit has already ended the run held by this
/// thread's scope. It stays true until the outermost guard drops, however the
/// planner has since rewrapped or flattened the stop error.
pub(crate) fn run_has_stopped() -> bool {
    PLAN_RUN_SCOPE.with(|scope| {
        scope
            .borrow()
            .as_ref()
            .is_some_and(DangerousCommandRunLimit::stopped)
    })
}

/// Issue #1238: the run-wide count of dangerous-command refusals.
///
/// It is shared through `RunSessionOptions`, so one planner step, the next step
/// of the same plan, and a repair session inside a step all read the same
/// total. It ignores the per-session success reset: every distinct or repeated
/// refusal adds one until the run stops. Nothing was executed for a counted
/// refusal.
#[derive(Debug, Default, Clone)]
pub(crate) struct DangerousCommandRunLimit {
    state: Arc<Mutex<DangerousCommandRunState>>,
}

impl DangerousCommandRunLimit {
    /// Count one refusal and return the run's new total.
    fn record(&self) -> usize {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.total += 1;
        state.total
    }

    /// Count one environment-listing refusal and return the run's new total and
    /// streak.
    fn record_listing(&self) -> (usize, usize) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.listing_total += 1;
        state.listing_streak += 1;
        (state.listing_total, state.listing_streak)
    }

    /// Issue #1662: a successful tool call ends the listing streak. The totals
    /// stay, and a refusal of any other kind does not come here.
    pub(super) fn note_successful_tool_call(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .listing_streak = 0;
    }

    fn mark_stopped(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .stopped = true;
    }

    fn stopped(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .stopped
    }

    /// How many dangerous-command refusals this run has accumulated.
    #[cfg(test)]
    pub(super) fn total(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .total
    }
}

/// Which of the two limits ended the run, recorded next to the unchanged
/// `repeat_count`. It never adds meaning to an existing field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopKind {
    /// The identical-message streak reached the reused repeat limit.
    Repeat,
    /// The run-wide cumulative cap was reached across distinct spellings.
    RunTotal,
    /// Environment-listing refusals in a row.
    ListingStreak,
    /// The run-wide cap on environment-listing refusals.
    ListingTotal,
}

impl StopKind {
    fn as_str(self) -> &'static str {
        match self {
            StopKind::Repeat => "repeat",
            StopKind::RunTotal => "run_total",
            StopKind::ListingStreak => "listing_streak",
            StopKind::ListingTotal => "listing_total",
        }
    }
}

/// Issue #1238: decide and record one dangerous-command refusal.
///
/// The existing `repeat_count` keeps its old meaning: on `tool_validation_error`
/// it is the consecutive-message count within this session, and on `loop_stop`
/// it is the same count excluding the occurrence that ended the run. The new
/// fields carry the run total (across steps and repairs), its fixed cap, and
/// which limit fired, so the cumulative policy is visible without redefining an
/// old field.
pub(super) fn record_refusal(
    run_limit: &DangerousCommandRunLimit,
    recoverable: &mut super::recoverable_tool_errors::RecoverableToolErrorState,
    tool: &str,
    error: &Error,
    repeat_limit: usize,
    events_path: Option<&Path>,
) -> bool {
    if crate::tools::bash::environment_listing_blocked_from_error(error) {
        RECORDED_CLASS.set(StructuralRefusal::EnvironmentListing);
        return record_listing_refusal(run_limit, tool, events_path);
    }
    RECORDED_CLASS.set(StructuralRefusal::Dangerous);
    let total = run_limit.record();
    // The identical-message streak is reused as before; the run total is what a
    // success cannot reset.
    let repeats = recoverable.record(tool, error);
    eval_events::emit(
        events_path,
        json!({
            "event": "tool_validation_error",
            "name": tool,
            "error_kind": "dangerous_command",
            "missing_arg": null,
            "repeat_count": repeats,
            "dangerous_command_run_total": total,
            "dangerous_command_run_limit": DANGEROUS_COMMAND_RUN_LIMIT,
        }),
    );
    let stop_kind = if repeats >= repeat_limit {
        Some(StopKind::Repeat)
    } else if total >= DANGEROUS_COMMAND_RUN_LIMIT {
        Some(StopKind::RunTotal)
    } else {
        None
    };
    let Some(stop_kind) = stop_kind else {
        return false;
    };
    run_limit.mark_stopped();
    eval_events::emit(
        events_path,
        json!({
            "event": "loop_stop",
            "reason": "recoverable_tool_error_repeated",
            "name": tool,
            "error_kind": "dangerous_command",
            "repeat_count": repeats - 1,
            "dangerous_command_run_total": total,
            "dangerous_command_run_limit": DANGEROUS_COMMAND_RUN_LIMIT,
            "dangerous_command_stop_kind": stop_kind.as_str(),
        }),
    );
    true
}

/// Issue #1662: record one environment-listing refusal. It leaves the old total
/// and the identical-message streak alone. `repeat_count` is the listing streak,
/// read as the old field is: including this refusal on `tool_validation_error`,
/// excluding it on `loop_stop`.
fn record_listing_refusal(
    run_limit: &DangerousCommandRunLimit,
    tool: &str,
    events_path: Option<&Path>,
) -> bool {
    let (listing_total, streak) = run_limit.record_listing();
    let total = run_limit
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .total;
    let event = |name: &str, repeat_count: usize| {
        json!({
            "event": name,
            "name": tool,
            "error_kind": ENVIRONMENT_LISTING_KIND,
            "repeat_count": repeat_count,
            "dangerous_command_run_total": total,
            "dangerous_command_run_limit": DANGEROUS_COMMAND_RUN_LIMIT,
            "environment_listing_run_total": listing_total,
            "environment_listing_run_limit": ENVIRONMENT_LISTING_RUN_LIMIT,
            "environment_listing_streak": streak,
        })
    };
    let mut refused = event("tool_validation_error", streak);
    refused["missing_arg"] = serde_json::Value::Null;
    eval_events::emit(events_path, refused);
    let stop_kind = if streak >= ENVIRONMENT_LISTING_STREAK_LIMIT {
        StopKind::ListingStreak
    } else if listing_total >= ENVIRONMENT_LISTING_RUN_LIMIT {
        StopKind::ListingTotal
    } else {
        return false;
    };
    run_limit.mark_stopped();
    let mut stopped = event("loop_stop", streak - 1);
    stopped["reason"] = json!("recoverable_tool_error_repeated");
    stopped["dangerous_command_stop_kind"] = json!(stop_kind.as_str());
    eval_events::emit(events_path, stopped);
    true
}

/// Issue #1238: the session-side effect targets of one refusal, grouped so the
/// leaf call site stays short.
pub(super) struct RefusalTargets<'a> {
    pub(super) post_write_completion:
        &'a mut super::super::post_write_completion::PostWriteCompletionTracker,
    pub(super) budget_closing: &'a mut super::super::budget_closing::BudgetClosing,
    pub(super) session: &'a mut crate::state::SessionSnapshot,
    pub(super) tool_call_id: Option<String>,
}

/// Issue #1238: the minimal call the loop needs — one function, one struct.
impl<'a> RefusalTargets<'a> {
    pub(super) fn new(
        post_write_completion: &'a mut super::super::post_write_completion::PostWriteCompletionTracker,
        budget_closing: &'a mut super::super::budget_closing::BudgetClosing,
        session: &'a mut crate::state::SessionSnapshot,
        tool_call_id: Option<String>,
    ) -> Self {
        Self {
            post_write_completion,
            budget_closing,
            session,
            tool_call_id,
        }
    }
}

/// Issue #1238: record one dangerous refusal that a Verify or Report step
/// rejected before the command ran, and hand the model the same safe guidance
/// the tool's own refusal gives.
///
/// It performs every side effect of the refusal (the recoverable mark, the
/// budget record, the run counter, the events, the stop) so the loop keeps only
/// a call. `Err` carries the stop message when the run must end; the caller
/// returns it unchanged, so the exit text is identical to the tool path.
pub(super) fn record_prejudged_refusal(
    run_limit: &DangerousCommandRunLimit,
    recoverable: &mut super::recoverable_tool_errors::RecoverableToolErrorState,
    tool: &str,
    repeat_limit: usize,
    events_path: Option<&Path>,
    targets: RefusalTargets<'_>,
) -> anyhow::Result<()> {
    targets
        .post_write_completion
        .note_recoverable_tool_error(tool);
    targets.budget_closing.note_bash_rejected(tool);
    let error = match PREJUDGED_CLASS.replace(StructuralRefusal::Dangerous) {
        StructuralRefusal::Dangerous => {
            anyhow::Error::new(crate::tools::bash::DangerousCommandBlocked)
        }
        StructuralRefusal::EnvironmentListing => {
            anyhow::Error::new(crate::tools::bash::EnvironmentListingBlocked)
        }
    };
    if record_refusal(
        run_limit,
        recoverable,
        tool,
        &error,
        repeat_limit,
        events_path,
    ) {
        return Err(run_stop());
    }
    targets
        .session
        .messages
        .push(crate::state::ConversationMessage::tool_result(
            tool,
            targets.tool_call_id,
            refusal_feedback(tool),
        ));
    Ok(())
}

/// Issue #1238: whether this error is the `Bash` tool's own dangerous-command
/// refusal. It answers true only for the host's refusal, identified by the
/// attached type or by the whole message being exactly the host's text. A model
/// string that merely contains the phrase, and any non-`Bash` tool error, do not
/// match, so classification never depends on a substring of model input.
pub(super) fn is_dangerous_block(tool: &str, error: &Error) -> bool {
    tool == "Bash"
        && (crate::tools::bash::dangerous_command_blocked_from_error(error)
            || crate::tools::bash::environment_listing_blocked_from_error(error)
            || error.to_string() == crate::tools::bash::STRUCTURAL_BLOCKED_MESSAGE)
}

/// Issue #1238: the typed session error that ends a run at any of these limits.
/// Its text names the kind of the refusal that ended it.
#[derive(Debug)]
struct DangerousCommandRunStop(StructuralRefusal);

impl std::fmt::Display for DangerousCommandRunStop {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.0 {
            StructuralRefusal::Dangerous => "dangerous_command",
            StructuralRefusal::EnvironmentListing => ENVIRONMENT_LISTING_KIND,
        };
        write!(formatter, "recoverable tool error repeated: {kind}")
    }
}

impl std::error::Error for DangerousCommandRunStop {}

/// The error both stop producers return.
pub(super) fn run_stop() -> Error {
    Error::new(DangerousCommandRunStop(RECORDED_CLASS.get()))
}

/// Issue #1238: whether this session error is the run's dangerous-command stop.
/// Only the type answers: an error that merely reads the same is not it, and
/// added context does not hide it.
pub(crate) fn is_run_cap_stop(error: &Error) -> bool {
    error.downcast_ref::<DangerousCommandRunStop>().is_some()
}

/// Issue #1238: the gate a planner recovery branch passes before it absorbs a
/// session error and goes on. Every other error is dropped here as before; the
/// dangerous-command stop is returned, because another model turn would spend
/// the allowance the cap exists to deny.
pub(crate) fn continue_unless_run_cap_stop(error: Error) -> anyhow::Result<()> {
    if is_run_cap_stop(&error) {
        Err(error)
    } else {
        Ok(())
    }
}

/// Issue #1238: whether the verifier refused a Verify or Report step's command
/// for its structural dangerous policy: either the error from the site that
/// judged a rewritten text says so, or its verdict on the whole command does.
/// A command that references a credential keeps its own refusal. The class of
/// the two judgements is kept for `verifier_class`.
pub(super) fn verifier_refused_structurally(
    command: &str,
    error: &Error,
    diagnosis: &crate::planner::verify::VerifyCommandDiagnosis,
) -> bool {
    let whole = (diagnosis.violation
        == Some(crate::planner::verify::VerifyCommandViolationKind::Blocked)
        && crate::tools::bash::blocked_reason(&diagnosis.normalized, false).as_deref()
            == Some(crate::tools::bash::STRUCTURAL_BLOCKED_MESSAGE))
    .then(|| crate::tools::bash::structural_refusal(&diagnosis.normalized))
    .flatten();
    let class = StructuralRefusal::stricter(
        whole,
        crate::planner::verify::structural_verify_refusal_class(error),
    );
    VERIFIER_CLASS.set(class);
    class.is_some() && crate::tools::sensitive_path::command_references_secret(command).is_none()
}

/// Issue #1238: the short guidance returned to the model. It names only safe
/// alternatives and never the words, symbols, or combinations that trigger the
/// refusal, so it cannot help the model probe or evade the filter. Issue #1662:
/// the class is that of the refusal just recorded.
pub(super) fn refusal_feedback(tool: &str) -> String {
    let advice = match RECORDED_CLASS.get() {
        StructuralRefusal::Dangerous => {
            "Use a safe alternative instead, such as deleting individual files you created (for example `rm path/to/file`) \
             or inspecting files with Read or Grep. Do not retry the same broad or destructive command."
        }
        StructuralRefusal::EnvironmentListing => {
            "Environment values are not shown. To examine a network problem, read the error of the failing command. \
             For other inspection, use Read or Grep."
        }
    };
    format!(
        "Tool call `{tool}` was refused before it ran: nothing was executed and no file was changed. {advice}"
    )
}
