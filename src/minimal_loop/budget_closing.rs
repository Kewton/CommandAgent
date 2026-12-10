//! Issue #957: an opt-in closing notice for the last three model calls of a
//! generic direct run, and a guard that keeps unresolved failures from being
//! reported as a normal final after that notice.
//!
//! When `COMMANDAGENT_BUDGET_CLOSING=once` is set, a generic MinimalLoop run
//! without a step kind, recovery obligation, phase scope, or completion
//! contract appends one fixed notice ([`NOTICE`], prompt version 1) to the
//! request that is actually sent when the remaining calls, counting the
//! current one, reach [`CLOSING_REMAINING_CALLS`]. Existing feedback stays in
//! front of it; a fresh-session retry carries the notice alone and still
//! sends no earlier history. Tools, permissions, and every iteration, time,
//! and retry limit stay as they are.
//!
//! From run start the run also keeps a ledger of unresolved failures: a
//! non-substituted Bash call that the existing execution-progress
//! classification counts as not successful, and a Write/Edit call that ended
//! in a recoverable error or rejection. A Bash failure is resolved only by a
//! later success of the same command; a Write/Edit failure only by a later
//! success that mechanically matches the failed operation. Anything that
//! cannot be identified stays unresolved. After the notice, every normal
//! final that already passed every existing check is deferred while one
//! entry remains, however many finals came before; the budget then ends the
//! run through the existing exhaustion path. The existing post-write read
//! confirmation, which also ends a direct run as a success, is held to the
//! same rule. Before the notice, finals are judged by the existing checks
//! alone. The notice is recorded only when the request that carried it was
//! handed to the client, which a [`DispatchWatch`] around that one provider
//! call observes; a call cancelled before that records nothing. When the same
//! request also carries the Issue #958 sentence, both share that request's
//! one [`RequestDispatch`] (Issue #965), decided by the #958 watch nearest
//! the client, so the notice is recorded exactly when that request was sent.
//!
//! Unset, empty, or `off` disables everything: no state, no event, and no
//! request change. Any other value is a configuration error that names the
//! variable but never the value. The ledger and the event carry counts and
//! fixed words only; no command, path, content, model text, tool output, or
//! secret leaves the run's memory.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::ops::DerefMut;
use std::path::{Component, Path, PathBuf};
#[cfg(test)]
use std::sync::Arc;

use anyhow::Error;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::eval_events;
use crate::planner::profile_descriptor::GENERIC_PROFILE_ID;
use crate::provider_call;
use crate::providers::streaming::CancelToken;
use crate::providers::{AssistantReply, ChatClient, ProviderResponseMetadata, ResponseTiming};
use crate::state::ConversationMessage;
use crate::tools::path_guard::normalize_workspace_path;
use crate::tools::registry::ToolSpec;
use crate::tools::{hidden_path, sensitive_path};

use super::execution_progress::ExecutionProgress;
use super::loop_run::{RunSessionOptions, RunSessionScope};

mod dispatch_state;
pub(crate) use dispatch_state::{CLOSED_ERROR, RequestDispatch};

/// The opt-in environment variable. It has no `ANVIL_*` legacy name.
pub(crate) const ENV_NAME: &str = "COMMANDAGENT_BUDGET_CLOSING";
/// Issue #1328: the opt-in switch for the earlier low-budget notice. Unset,
/// empty, or `off` disables it; `once` enables it. It has no `ANVIL_*` legacy
/// name, and the low-budget wrap-up leaf reads it once at run start.
pub(crate) const EARLY_LOW_BUDGET_ENV_NAME: &str = "COMMANDAGENT_EARLY_LOW_BUDGET_NOTICE";
/// Version of [`NOTICE`]; recorded in every event.
pub(crate) const PROMPT_VERSION: u32 = 1;
/// The notice goes into the request sent when this many calls remain,
/// counting the current one.
pub(crate) const CLOSING_REMAINING_CALLS: usize = 3;
/// Event name.
pub(crate) const EVENT: &str = "budget_closing";

/// The fixed closing notice (prompt version 1, Issue #957).
pub(crate) const NOTICE: &str = "残りの呼出しは現在の回を含めて3回です。新しい改善や作り直しは始めないでください。必要な変更が残っていれば最小限で行い、確認を1回実行してください。確認が成功したら tool を呼ばずに、変えた file・実行した確認・その結果を報告して終えてください。確認が失敗した、または実行できなかったときは成功と書かず、残っている問題を報告してください。";

/// The fixed feedback that replaces a deferred final.
pub(crate) const DEFERRAL_FEEDBACK: &str = "失敗した確認または書込みが残っています。直して同じ確認を通すか、未完了として報告してください。";

/// The blocking reason recorded when a final is deferred.
pub(crate) const DEFERRAL_BLOCKING_REASON: &str = "unresolved failure after budget closing";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClosingMode {
    Off,
    Once,
}

/// Parses the raw environment value. The error never contains the value.
pub(crate) fn parse_mode(raw: Option<&OsStr>) -> anyhow::Result<ClosingMode> {
    let Some(raw) = raw else {
        return Ok(ClosingMode::Off);
    };
    match raw.to_str().map(str::trim) {
        Some("" | "off") => Ok(ClosingMode::Off),
        Some("once") => Ok(ClosingMode::Once),
        _ => anyhow::bail!("invalid {ENV_NAME}: expected unset, empty, `off`, or `once`"),
    }
}

#[cfg(not(test))]
fn read_env() -> Option<OsString> {
    std::env::var_os(ENV_NAME)
}

#[cfg(test)]
thread_local! {
    /// Unit tests set the mode per thread so a parallel test never sees it.
    static TEST_ENV: std::cell::RefCell<Option<OsString>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn read_env() -> Option<OsString> {
    TEST_ENV.with(|value| value.borrow().clone())
}

/// Issue #1265: the leaf tests set the opt-in per thread, exactly as this
/// module's own tests do, so the low-budget wrap-up can prove it stays silent
/// whenever the closing notice is active.
#[cfg(test)]
pub(crate) fn set_mode_for_test(setting: Option<&str>) {
    TEST_ENV.with(|value| *value.borrow_mut() = setting.map(OsString::from));
}

/// Whether the run is a generic direct run without a completion contract.
pub(crate) fn in_scope(config: &Config, options: &RunSessionOptions, contract: bool) -> bool {
    options.scope == RunSessionScope::MinimalLoop
        && options.step_kind.is_none()
        && options.phase_scope.is_none()
        && options.recovery_obligation.is_none()
        && config.profile == GENERIC_PROFILE_ID
        && !contract
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Disabled,
    Armed,
    Noticed,
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventPhase {
    Notice,
    FinalAccepted,
    FinalDeferred,
    ExhaustedAfterNotice,
}

impl EventPhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Notice => "notice",
            Self::FinalAccepted => "final_accepted",
            Self::FinalDeferred => "final_deferred",
            Self::ExhaustedAfterNotice => "exhausted_after_notice",
        }
    }

    fn guard_reason(self) -> &'static str {
        match self {
            Self::Notice => "remaining_calls_reached",
            Self::FinalAccepted => "no_unresolved_failure",
            Self::FinalDeferred => "unresolved_failure",
            Self::ExhaustedAfterNotice => "iteration_budget_exhausted",
        }
    }
}

/// A failed Edit, identified by everything that made the operation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EditOperation {
    path: String,
    old: String,
    new: String,
    replace_all: bool,
}

/// A failed Write, identified by its target and a digest of its content.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WriteOperation {
    path: String,
    digest: [u8; 32],
}

/// Unresolved failures of the run. Entries are bounded by the run's tool
/// calls, which the existing iteration limit bounds.
#[derive(Debug, Default)]
struct Ledger {
    bash: BTreeSet<String>,
    unidentified_bash: usize,
    edits: Vec<EditOperation>,
    writes: Vec<WriteOperation>,
    unidentified_writes: usize,
    resolved: usize,
    rejected_bash: usize,
}

impl Ledger {
    fn unresolved_bash(&self) -> usize {
        self.bash.len() + self.unidentified_bash
    }

    fn unresolved_writes(&self) -> usize {
        self.edits.len() + self.writes.len() + self.unidentified_writes
    }

    fn unresolved(&self) -> usize {
        self.unresolved_bash() + self.unresolved_writes()
    }
}

/// Per-run closing state.
#[derive(Debug)]
pub(crate) struct BudgetClosing {
    phase: Phase,
    events_path: Option<PathBuf>,
    root: PathBuf,
    ledger: Ledger,
    /// `(iteration, remaining_calls, iteration_limit)` of a composed notice
    /// that is not yet known to be in a sent request.
    staged: Option<(usize, usize, usize)>,
    /// The same, once the built request was found to carry the notice and
    /// before the provider call returned.
    awaiting_dispatch: Option<(usize, usize, usize)>,
    /// Leaf tests hold the notice request's worker before it dispatches.
    #[cfg(test)]
    dispatch_gate: Option<Arc<tests::DispatchGate>>,
    /// A Bash call of the current tool was refused before it ran; its
    /// execution-progress observation is not a check result.
    bash_refused_before_run: bool,
    iteration_limit: usize,
    deferrals: usize,
}

impl BudgetClosing {
    /// Reads the environment once, at run start, and builds the run's state.
    pub(crate) fn start(
        config: &Config,
        options: &RunSessionOptions,
        completion_contract: bool,
    ) -> anyhow::Result<Self> {
        let mode = parse_mode(read_env().as_deref())?;
        let enabled = mode == ClosingMode::Once && in_scope(config, options, completion_contract);
        Ok(Self::new(
            enabled,
            config.eval_events_path.as_deref(),
            &config.workspace_root,
        ))
    }

    /// An enabled state for the tests of the leaf that shares a request with
    /// this one (Issue #965).
    #[cfg(test)]
    pub(crate) fn enabled(events_path: Option<&Path>, root: &Path) -> Self {
        Self::new(true, events_path, root)
    }

    fn new(enabled: bool, events_path: Option<&Path>, root: &Path) -> Self {
        Self {
            phase: if enabled {
                Phase::Armed
            } else {
                Phase::Disabled
            },
            events_path: events_path.map(Path::to_path_buf),
            root: root.to_path_buf(),
            ledger: Ledger::default(),
            staged: None,
            awaiting_dispatch: None,
            #[cfg(test)]
            dispatch_gate: None,
            bash_refused_before_run: false,
            iteration_limit: 0,
            deferrals: 0,
        }
    }

    /// Whether the closing notice is active for this run. Issue #1265 reads
    /// this once at run start: the low-budget wrap-up stays completely silent
    /// whenever the closing notice is active, so the two can never share a run.
    pub(crate) fn is_enabled(&self) -> bool {
        self.phase != Phase::Disabled
    }

    /// The feedback for the request about to be built. Returns `pending`
    /// unchanged unless this request is the closing one, in which case the
    /// notice follows the existing feedback (or stands alone).
    pub(crate) fn request_feedback<'a>(
        &mut self,
        remaining_iterations: usize,
        iteration_limit: usize,
        pending: Option<&'a str>,
    ) -> Option<Cow<'a, str>> {
        let remaining_calls = remaining_iterations + 1;
        if self.phase != Phase::Armed
            || iteration_limit <= CLOSING_REMAINING_CALLS
            || remaining_calls != CLOSING_REMAINING_CALLS
        {
            return pending.map(Cow::Borrowed);
        }
        let iteration = iteration_limit - remaining_iterations;
        self.staged = Some((iteration, remaining_calls, iteration_limit));
        Some(Cow::Owned(match pending {
            Some(pending) => format!("{pending}\n\n{NOTICE}"),
            None => NOTICE.to_string(),
        }))
    }

    /// Called with the final messages of the request about to be handed to
    /// the provider call. A composed notice is kept for
    /// [`Self::note_provider_call`] only when that request really carries it.
    pub(crate) fn note_request(&mut self, messages: &[ConversationMessage]) {
        let staged = self.staged.take();
        self.awaiting_dispatch = staged.filter(|_| {
            self.phase == Phase::Armed
                && messages
                    .iter()
                    .any(|message| message.content.contains(NOTICE))
        });
    }

    /// Runs the existing provider call
    /// ([`provider_call::chat_with_cancel_and_stream`]) with the same
    /// arguments and returns its outcome unchanged. Every request but the one
    /// that carries the notice, and every request of a disabled or
    /// out-of-scope run, hands `client` itself to the provider call.
    ///
    /// The notice request alone hands over a private [`DispatchWatch`]
    /// instead. The watch and this function share one state per request,
    /// which moves once, either `Pending → Dispatched` (the watch, right
    /// before it asks the client) or `Pending → Closed` (this function, once
    /// the provider call returned). The notice is recorded exactly when the
    /// request was dispatched, including a call interrupted after that; a
    /// call that returned first (a cancel before dispatch, or a cancel while
    /// the provider call's worker had not yet reached the client) records
    /// nothing, and the watch then never asks the client.
    ///
    /// `inner` is the dispatch state of a guard inside `client` (the Issue
    /// #958 watch of a request that also carries its sentence). The notice
    /// request then shares it: that inner guard, nearer the client, takes the
    /// one decision, and this function reads the same answer, so the notice is
    /// recorded exactly when the request was sent (Issue #965). Without an
    /// inner guard the watch decides on a state of its own, as before.
    ///
    /// Cancel behavior change, limited to the notice request of an enabled
    /// run: when the provider call has already returned (interrupted) before
    /// its worker reaches the client, the worker no longer sends that request
    /// late; it returns the interruption error instead. Every other request
    /// behaves exactly as before.
    pub(crate) fn chat_with_cancel_and_stream<F>(
        &mut self,
        client: &mut dyn ChatClient,
        inner: Option<RequestDispatch>,
        config: &Config,
        request: provider_call::ProviderChatRequest<'_>,
        is_cancelled: F,
        on_chunk: &mut (dyn FnMut(&str) -> anyhow::Result<()> + '_),
    ) -> provider_call::ProviderCallOutcome
    where
        F: Fn() -> bool,
    {
        let Some((iteration, remaining_calls, iteration_limit)) = self.awaiting_dispatch.take()
        else {
            return provider_call::chat_with_cancel_and_stream(
                client,
                config,
                request,
                is_cancelled,
                on_chunk,
            );
        };
        let decides = inner.is_none();
        let state = inner.unwrap_or_else(RequestDispatch::new);
        let mut watch = DispatchWatch {
            inner: client,
            state: state.clone(),
            decides,
            #[cfg(test)]
            gate: self.dispatch_gate.clone(),
        };
        let outcome = provider_call::chat_with_cancel_and_stream(
            &mut watch,
            config,
            request,
            is_cancelled,
            on_chunk,
        );
        if state.close() && self.phase == Phase::Armed {
            self.phase = Phase::Noticed;
            self.iteration_limit = iteration_limit;
            self.emit(EventPhase::Notice, iteration, remaining_calls);
        }
        outcome
    }

    fn recording(&self) -> bool {
        matches!(self.phase, Phase::Armed | Phase::Noticed)
    }

    /// A non-substituted Bash call reached the execution-progress
    /// classification. `command` is the same recovered command string the
    /// classification uses.
    pub(crate) fn note_bash(&mut self, command: Option<&str>, progress: ExecutionProgress) {
        if std::mem::take(&mut self.bash_refused_before_run) || !self.recording() {
            return;
        }
        let command = command.map(str::trim).filter(|command| !command.is_empty());
        match (progress, command) {
            (ExecutionProgress::NotSuccessful, Some(command)) => {
                self.ledger.bash.insert(command.to_string());
            }
            (ExecutionProgress::NotSuccessful, None) => self.ledger.unidentified_bash += 1,
            (ExecutionProgress::New | ExecutionProgress::Repeated, Some(command)) => {
                if self.ledger.bash.remove(command) {
                    self.ledger.resolved += 1;
                }
            }
            (ExecutionProgress::New | ExecutionProgress::Repeated, None) => {}
        }
    }

    /// A Bash call was refused or replaced by policy before it ran. It is
    /// neither a failure nor a success; only the count is kept.
    pub(crate) fn note_bash_rejected(&mut self, tool_name: &str) {
        if self.recording() && tool_name == "Bash" {
            self.ledger.rejected_bash += 1;
        }
    }

    /// A tool call ended in a recoverable error. A Write or Edit is a write
    /// failure. A Bash call that the tool layer refused before running it
    /// (see [`bash_refused_before_run`]) is counted as refused, and the
    /// execution-progress observation that follows for the same call is not
    /// recorded as a check result. A Bash error that does not prove the
    /// command never ran (a timeout, anything unknown) is left to that
    /// observation and stays a failure.
    pub(crate) fn note_tool_error(&mut self, tool_name: &str, arguments: &Value, error: &Error) {
        self.bash_refused_before_run = false;
        if tool_name == "Bash" {
            if bash_refused_before_run(error) {
                self.bash_refused_before_run = true;
                self.note_bash_rejected(tool_name);
            }
            return;
        }
        self.note_write_failure(tool_name, arguments);
    }

    /// A Write or Edit call ended in a recoverable error or was rejected.
    pub(crate) fn note_write_failure(&mut self, tool_name: &str, arguments: &Value) {
        if !self.recording() {
            return;
        }
        match tool_name {
            "Edit" => match self.edit_operation(arguments) {
                Some(operation) => self.ledger.edits.push(operation),
                None => self.ledger.unidentified_writes += 1,
            },
            "Write" => match self.write_operation(arguments) {
                Some((operation, _)) => self.ledger.writes.push(operation),
                None => self.ledger.unidentified_writes += 1,
            },
            _ => {}
        }
    }

    /// A Write or Edit call succeeded. Only entries the success mechanically
    /// matches are resolved.
    pub(crate) fn note_write_success(&mut self, tool_name: &str, arguments: &Value) {
        if !self.recording() {
            return;
        }
        let before = self.ledger.unresolved_writes();
        if tool_name == "Edit"
            && let Some(operation) = self.edit_operation(arguments)
        {
            self.ledger.edits.retain(|failed| *failed != operation);
        } else if tool_name == "Write"
            && let Some((operation, content)) = self.write_operation(arguments)
        {
            self.ledger.writes.retain(|failed| *failed != operation);
            self.ledger.edits.retain(|failed| {
                failed.path != operation.path || !edit_effect_present(failed, content)
            });
        }
        self.ledger.resolved += before - self.ledger.unresolved_writes();
    }

    /// Called at a normal assistant final that already passed every existing
    /// completion check. Returns the deferral feedback when the final must
    /// not be returned; `None` lets the run return it unchanged.
    pub(crate) fn before_normal_final(
        &mut self,
        iteration: usize,
        remaining_iterations: usize,
    ) -> Option<&'static str> {
        self.guard_success(iteration, remaining_iterations)
    }

    /// Called when the existing post-write read confirmation is about to end
    /// the run as a success. It applies the same rule and records the same
    /// events as [`Self::before_normal_final`]. When it returns the feedback,
    /// the run does not stop there: there is no assistant answer to remove,
    /// so the tool results stay in the history, the feedback goes into the
    /// next request, and the loop continues inside its existing budget.
    pub(crate) fn before_post_write_read_completion(
        &mut self,
        iteration: usize,
        remaining_iterations: usize,
    ) -> Option<&'static str> {
        self.guard_success(iteration, remaining_iterations)
    }

    fn guard_success(
        &mut self,
        iteration: usize,
        remaining_iterations: usize,
    ) -> Option<&'static str> {
        if self.phase != Phase::Noticed {
            return None;
        }
        let remaining_calls = remaining_iterations + 1;
        if self.ledger.unresolved() > 0 {
            self.deferrals += 1;
            self.emit(EventPhase::FinalDeferred, iteration, remaining_calls);
            return Some(DEFERRAL_FEEDBACK);
        }
        self.phase = Phase::Finished;
        self.emit(EventPhase::FinalAccepted, iteration, remaining_calls);
        None
    }

    /// The run left the loop because its iteration budget was spent.
    pub(crate) fn note_budget_exhausted(&mut self) {
        if self.phase != Phase::Noticed {
            return;
        }
        self.phase = Phase::Finished;
        self.emit(EventPhase::ExhaustedAfterNotice, self.iteration_limit, 0);
    }

    /// The target as the tools normalize it, then rebuilt from its
    /// `Path::components()`: `.` components and repeated or trailing
    /// separators do not make a different target (`a//b`, `a/./b`, and `a/b`
    /// are one target). `..` is kept as written and never resolved, so
    /// paths that still differ are different targets.
    fn workspace_path(&self, arguments: &Value) -> Option<String> {
        let raw = arguments.get("path")?.as_str()?;
        let path = match normalize_workspace_path(&self.root, raw) {
            Ok(Some(normalization)) => normalization.relative,
            Ok(None) | Err(_) => raw.to_string(),
        };
        let path: PathBuf = Path::new(&path)
            .components()
            .filter(|component| *component != Component::CurDir)
            .collect();
        Some(path.to_string_lossy().into_owned())
    }

    fn edit_operation(&self, arguments: &Value) -> Option<EditOperation> {
        Some(EditOperation {
            path: self.workspace_path(arguments)?,
            old: arguments.get("old_string")?.as_str()?.to_string(),
            new: arguments.get("new_string")?.as_str()?.to_string(),
            replace_all: arguments
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    fn write_operation<'a>(&self, arguments: &'a Value) -> Option<(WriteOperation, &'a str)> {
        let content = arguments.get("content")?.as_str()?;
        let operation = WriteOperation {
            path: self.workspace_path(arguments)?,
            digest: Sha256::digest(content.as_bytes()).into(),
        };
        Some((operation, content))
    }

    fn emit(&self, phase: EventPhase, iteration: usize, remaining_calls: usize) {
        eval_events::emit(
            self.events_path.as_deref(),
            json!({
                "event": EVENT,
                "phase": phase.as_str(),
                "guard_reason": phase.guard_reason(),
                "prompt_version": PROMPT_VERSION,
                "iteration": iteration,
                "iteration_limit": self.iteration_limit,
                "remaining_calls": remaining_calls,
                "unresolved_bash_failures": self.ledger.unresolved_bash(),
                "unresolved_write_failures": self.ledger.unresolved_writes(),
                "resolved_failures": self.ledger.resolved,
                "policy_rejected_bash": self.ledger.rejected_bash,
                "final_deferrals": self.deferrals,
            }),
        );
    }
}

/// Whether a successful Write's whole content shows the failed Edit's effect:
/// the replacement is present and the replaced text is gone. When the
/// replacement contains the replaced text, or the Edit had no replaced text,
/// no content can show that the failed operation was carried out, so the
/// Edit is never resolved by a Write (only by the same Edit succeeding).
fn edit_effect_present(failed: &EditOperation, content: &str) -> bool {
    !failed.old.is_empty()
        && !failed.new.contains(&failed.old)
        && content.contains(&failed.new)
        && !content.contains(&failed.old)
}

/// The leading words of the host's own messages for a Bash call the tool
/// layer refused before running it: a missing argument, a refused path
/// (`bash_path_confinement_error:`, also the summary of a blocked outcome),
/// or a frozen protected path. They are matched only at the very start of
/// the message, which the host writes; a command or its output never comes
/// first.
const REFUSED_BEFORE_RUN_PREFIXES: [&str; 3] = [
    "missing string argument `",
    "bash_path_confinement_error:",
    "protected_path_mutation_rejected:",
];

/// Whether a recoverable Bash error shows that the tool layer refused the
/// command before running it: a typed engine-private or sensitive path
/// refusal, or a message that starts with one of
/// [`REFUSED_BEFORE_RUN_PREFIXES`]. The message is never searched: a
/// timeout reports the command and its output after `command_timeout:`, so a
/// word there proves nothing. Anything else, a timeout or an unknown error,
/// counts as a command that may have run.
fn bash_refused_before_run(error: &Error) -> bool {
    if hidden_path::access_from_error(error).is_some()
        || sensitive_path::refusal_from_error(error).is_some()
    {
        return true;
    }
    let message = error.to_string();
    REFUSED_BEFORE_RUN_PREFIXES
        .iter()
        .any(|prefix| message.starts_with(prefix))
}

/// A [`ChatClient`] that forwards every call unchanged to the client it
/// wraps, except that `chat` and `chat_stream` first take the request's
/// shared state from pending to dispatched; when the run already closed the
/// request they return the interruption error without asking the client.
/// When a guard inside the wrapped client shares the state (`decides` is
/// false), that guard takes the decision instead and this one forwards.
/// Requests, replies, stream chunks, errors, cancellation, timing, and
/// metadata otherwise pass through as they are.
///
/// Ownership and visibility: a watch is created only inside
/// [`BudgetClosing::chat_with_cancel_and_stream`], handed only to
/// [`provider_call::chat_with_cancel_and_stream`] (which clones it for its
/// worker), and dropped when that call returns. The type and every way to
/// reach the wrapped client stay private to this module, so no caller can
/// talk to a client around the provider call through it.
struct DispatchWatch<C> {
    inner: C,
    state: RequestDispatch,
    decides: bool,
    #[cfg(test)]
    gate: Option<Arc<tests::DispatchGate>>,
}

impl<C> DispatchWatch<C> {
    /// Takes the state to dispatched, or finds it already dispatched (a
    /// second call of the same request). False when the run closed it.
    /// True without a decision when the inner guard decides.
    fn dispatch(&self) -> bool {
        #[cfg(test)]
        if let Some(gate) = &self.gate {
            gate.hold();
        }
        let proceed = !self.decides || self.state.dispatch();
        #[cfg(test)]
        if let Some(gate) = &self.gate {
            gate.decided(proceed);
        }
        proceed
    }
}

impl<C> ChatClient for DispatchWatch<C>
where
    C: DerefMut + Send,
    C::Target: ChatClient,
{
    fn label(&self) -> &str {
        self.inner.label()
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(DispatchWatch {
            inner: self.inner.boxed_clone(),
            state: self.state.clone(),
            decides: self.decides,
            #[cfg(test)]
            gate: self.gate.clone(),
        })
    }

    fn supports_native_tools(&self, model: &str) -> bool {
        self.inner.supports_native_tools(model)
    }

    fn allows_xml_fallback(&self) -> bool {
        self.inner.allows_xml_fallback()
    }

    fn parses_xml_tool_calls_before_host(&self) -> bool {
        self.inner.parses_xml_tool_calls_before_host()
    }

    fn supports_ollama_think(&self) -> bool {
        self.inner.supports_ollama_think()
    }

    fn take_response_timing(&mut self) -> Option<ResponseTiming> {
        self.inner.take_response_timing()
    }

    fn take_reasoning_carry(
        &mut self,
    ) -> Option<crate::providers::reasoning_replay::ReasoningCarry> {
        self.inner.take_reasoning_carry()
    }

    fn take_response_metadata(&mut self) -> Option<ProviderResponseMetadata> {
        self.inner.take_response_metadata()
    }

    fn set_cancel_token(&mut self, token: CancelToken) {
        self.inner.set_cancel_token(token);
    }

    fn provider_turn_carried_result(&mut self) {
        self.inner.provider_turn_carried_result();
    }

    fn supports_streaming(&self) -> bool {
        self.inner.supports_streaming()
    }

    fn supports_streaming_for_model(&self, model: &str) -> bool {
        self.inner.supports_streaming_for_model(model)
    }

    /// Issue #1142: the opt-in the wrapped client carries is passed through, so
    /// a non-interactive Executor or Repair streams even under this watch.
    fn transport_streaming(&self) -> bool {
        self.inner.transport_streaming()
    }

    fn chat_stream(
        &mut self,
        model: &str,
        messages: &[ConversationMessage],
        tools: &[ToolSpec],
        native_tools_enabled: bool,
        on_chunk: &mut dyn FnMut(&str) -> anyhow::Result<()>,
    ) -> anyhow::Result<AssistantReply> {
        if !self.dispatch() {
            anyhow::bail!(CLOSED_ERROR);
        }
        self.inner
            .chat_stream(model, messages, tools, native_tools_enabled, on_chunk)
    }

    fn chat(
        &mut self,
        model: &str,
        messages: &[ConversationMessage],
        tools: &[ToolSpec],
        native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        if !self.dispatch() {
            anyhow::bail!(CLOSED_ERROR);
        }
        // Called only from inside the provider call, which handed this client
        // over; the forwarding form matches the other wrappers
        // (`src/planner/pipeline.rs`).
        ChatClient::chat(
            &mut *self.inner,
            model,
            messages,
            tools,
            native_tools_enabled,
        )
    }
}

#[cfg(test)]
mod transport_streaming_tests {
    //! Issue #1142: the wrapper passes the wrapped client's opt-in through, so a
    //! non-interactive Executor or Repair still streams under it.

    use super::{DispatchWatch, RequestDispatch};
    use crate::providers::{AssistantReply, ChatClient};
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolSpec;

    #[derive(Clone)]
    struct OptedIn;

    impl ChatClient for OptedIn {
        fn label(&self) -> &str {
            "opted-in"
        }
        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }
        fn transport_streaming(&self) -> bool {
            true
        }
        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            Ok(AssistantReply::text(""))
        }
    }

    #[test]
    fn the_watch_reports_the_wrapped_opt_in() {
        let watch = DispatchWatch {
            inner: Box::new(OptedIn),
            state: RequestDispatch::new(),
            decides: true,
            gate: None,
        };
        assert!(watch.transport_streaming());
        assert!(watch.boxed_clone().transport_streaming());
    }
}

#[cfg(test)]
mod tests;
