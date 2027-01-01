use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::bail;
use serde::Serialize;
use serde_json::{Value, json};

use crate::config::bash_timeout::CallLimit;
use crate::eval_events;
use crate::mode::ExecutionMode;

use super::args_recovery::recover_tool_arguments;
use super::path_guard::{
    WorkspacePathNormalizationKind, normalize_absolute_workspace_glob, normalize_workspace_path,
    normalize_workspace_path_for_existing_target, resolve_existing_checked, resolve_for_create,
};
use super::repeated_read::{COMPACT_HEAD_LINES, ReadDecision, RepeatedReadCache};
use super::workspace_policy::{WorkspacePolicy, ensure_tool_path_allowed};
use super::workspace_scope::bash_decision::{BashAnswer, BashDecision, answer_in_tool};

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub root: PathBuf,
    pub mode: ExecutionMode,
    pub auto_approve: bool,
    pub interactive_approval: bool,
    pub offline: bool,
    pub workspace_policy: WorkspacePolicy,
    pub eval_events_path: Option<PathBuf>,
    pub expected_paths: Vec<String>,
    pub protected_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolSpec {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionSpec,
}

#[derive(Debug, Clone, Serialize)]
pub struct FunctionSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone)]
pub struct ToolRegistry {
    specs: Vec<ToolSpec>,
    extensions: BTreeMap<String, super::extension::ExtensionTool>,
    repeated_reads: Arc<Mutex<RepeatedReadCache>>,
    /// Issue #972: when set, the only names published and executed.
    allowlist: Option<Arc<BTreeSet<String>>>,
    /// Issue #974: tools with the `propose-artifacts` effect. Empty unless admitted.
    proposals: BTreeMap<String, Arc<super::profile_tools::effects::ProposalTool>>,
    /// Issue #1416: the session's spill store, absent outside a session.
    spill: Arc<Mutex<Option<super::output_spill::SpillHandle>>>,
}

/// Issue #976: a registry for one tool call of one reply. A profile tool's call is a submission
/// of the run's wallet; every other tool runs as it does through [`ToolRegistry`].
pub(crate) struct CallRegistry<'a> {
    registry: &'a ToolRegistry,
    budget: Option<crate::structured_budget::submission::CallBudget>,
    bash_access: Option<&'a BashDecision>,
    /// Issue #1661: what the step has left when the call starts.
    step_remaining: Duration,
}

impl<'a> CallRegistry<'a> {
    /// Bound the Bash tool by the time the step has left.
    pub(crate) fn with_step_remaining(mut self, remaining: Duration) -> Self {
        self.step_remaining = remaining;
        self
    }

    /// Carry the container answer made before the call to the Bash tool.
    pub(crate) fn with_bash_access(mut self, access: Option<&'a BashDecision>) -> Self {
        self.bash_access = access;
        self
    }

    pub(crate) fn execute_with_cancel<F, G>(
        &self,
        name: &str,
        arguments: &Value,
        context: &ToolContext,
        is_cancelled: F,
        is_force_cancelled: G,
    ) -> anyhow::Result<String>
    where
        F: Fn() -> bool,
        G: Fn() -> bool,
    {
        self.registry.execute_counted(
            name,
            arguments,
            context,
            self,
            is_cancelled,
            is_force_cancelled,
        )
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self {
            specs: default_tool_specs(),
            extensions: BTreeMap::new(),
            repeated_reads: Arc::new(Mutex::new(RepeatedReadCache::default())),
            allowlist: None,
            proposals: BTreeMap::new(),
            spill: Arc::new(Mutex::new(None)),
        }
    }
}

impl ToolRegistry {
    /// Issue #1416: attaches the session's spill store so the `"Bash"` branch
    /// can save truncated streams and allow reads from the session dirs.
    pub fn set_spill_handle(&self, handle: super::output_spill::SpillHandle) {
        *self
            .spill
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handle);
    }

    fn spill_handle(&self) -> Option<super::output_spill::SpillHandle> {
        self.spill
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
    pub fn with_extensions(
        extensions: impl IntoIterator<Item = super::extension::ExtensionTool>,
    ) -> anyhow::Result<Self> {
        let mut registry = Self::default();
        for extension in extensions {
            registry.register_extension(extension)?;
        }
        Ok(registry)
    }

    /// Issue #972: a registry limited to the given builtins and tools. Names are
    /// checked for collisions against every builtin before any is removed.
    #[cfg(test)]
    pub(crate) fn with_profile_tools(
        tools: impl IntoIterator<Item = super::extension::ExtensionTool>,
        builtin_tools: &[String],
    ) -> anyhow::Result<Self> {
        Self::with_profile_tools_and_proposals(tools, [], builtin_tools)
    }

    /// Issue #974: the same, with proposal tools. Their names meet the same check, against
    /// every builtin before any is removed.
    pub(crate) fn with_profile_tools_and_proposals(
        tools: impl IntoIterator<Item = super::extension::ExtensionTool>,
        proposals: impl IntoIterator<Item = Arc<super::profile_tools::effects::ProposalTool>>,
        builtin_tools: &[String],
    ) -> anyhow::Result<Self> {
        let mut registry = Self::with_extensions(tools)?;
        for proposal in proposals {
            let name = proposal.name().to_string();
            if registry.specs.iter().any(|spec| spec.function.name == name) {
                bail!("duplicate tool name: {name}");
            }
            registry.specs.push(proposal.spec().clone());
            registry.proposals.insert(name, proposal);
        }
        let allowed = registry
            .extensions
            .keys()
            .chain(registry.proposals.keys())
            .chain(builtin_tools)
            .cloned()
            .collect::<BTreeSet<_>>();
        registry
            .specs
            .retain(|spec| allowed.contains(&spec.function.name));
        registry.allowlist = Some(Arc::new(allowed));
        Ok(registry)
    }

    /// Whether this name may run. Every execution path checks it, because a
    /// model can return a name that was never published.
    pub(crate) fn allows(&self, name: &str) -> bool {
        self.allowlist
            .as_ref()
            .is_none_or(|allowed| allowed.contains(name))
    }

    pub fn register_extension(
        &mut self,
        extension: super::extension::ExtensionTool,
    ) -> anyhow::Result<()> {
        let name = extension.name().to_string();
        if self.specs.iter().any(|spec| spec.function.name == name) {
            bail!("duplicate tool name: {name}");
        }
        self.specs.push(extension.spec().clone());
        self.extensions.insert(name, extension);
        Ok(())
    }

    pub fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    /// Issue #974: what a proposal tool committed since the last call, from its receipts.
    /// A session records these instead of guessing from a tool name or its arguments.
    pub(crate) fn take_committed_paths(&self) -> Vec<String> {
        self.proposals
            .values()
            .flat_map(|proposal| proposal.take_committed_paths())
            .collect()
    }

    /// Issue #975: whether a declared stage names this tool.
    pub(crate) fn is_stage_tool(&self, name: &str) -> bool {
        self.proposals
            .get(name)
            .is_some_and(|proposal| proposal.has_stage())
    }

    /// Issue #975: what stage calls did since the last call. The loop's only view of them: it
    /// never reads an answer's text.
    pub(crate) fn take_stage_notes(&self) -> Vec<crate::planner::structured_stages::StageNote> {
        self.proposals
            .values()
            .flat_map(|proposal| proposal.take_stage_notes())
            .collect()
    }

    pub fn execute(
        &self,
        name: &str,
        arguments: &Value,
        context: &ToolContext,
    ) -> anyhow::Result<String> {
        self.execute_with_cancel(name, arguments, context, || false, || false)
    }

    pub fn execute_with_cancel<F, G>(
        &self,
        name: &str,
        arguments: &Value,
        context: &ToolContext,
        is_cancelled: F,
        is_force_cancelled: G,
    ) -> anyhow::Result<String>
    where
        F: Fn() -> bool,
        G: Fn() -> bool,
    {
        let call = CallRegistry {
            registry: self,
            budget: None,
            bash_access: None,
            step_remaining: Duration::MAX,
        };
        call.execute_with_cancel(name, arguments, context, is_cancelled, is_force_cancelled)
    }

    /// Issue #976: this registry for the call at `call_index` of the reply `response` names, under
    /// the run's wallet when there is one. With none it is this registry as it is.
    pub(crate) fn for_call(
        &self,
        config: &crate::config::Config,
        response: Option<crate::structured_budget::identity::ResponseIdentity>,
        call_index: usize,
    ) -> CallRegistry<'_> {
        CallRegistry {
            registry: self,
            budget: crate::structured_budget::submission::for_call(config, response, call_index),
            bash_access: None,
            step_remaining: Duration::MAX,
        }
    }

    fn execute_counted<F, G>(
        &self,
        name: &str,
        arguments: &Value,
        context: &ToolContext,
        call: &CallRegistry<'_>,
        is_cancelled: F,
        is_force_cancelled: G,
    ) -> anyhow::Result<String>
    where
        F: Fn() -> bool,
        G: Fn() -> bool,
    {
        if !self.allows(name) {
            bail!("unknown tool: {name} is not in the selected profile's tool allowlist");
        }
        if let Some(proposal) = self.proposals.get(name) {
            return proposal.execute_under(call.budget.as_ref(), arguments, context, &|| {
                is_cancelled() || is_force_cancelled()
            });
        }
        if let Some(extension) = self.extensions.get(name) {
            return extension.execute(arguments, context);
        }
        enforce_mode(name, context.mode)?;
        let recovered = recover_tool_arguments(name, arguments.clone());
        let arguments = &recovered.arguments;
        let saved_dirs = self
            .spill_handle()
            .map(|spill| spill.store().allowed_read_dirs())
            .unwrap_or_default();
        if let Some(error) =
            crate::tools::workspace_scope::paths::container_argument_rejection_in_session(
                name,
                arguments,
                &context.root,
                &saved_dirs,
            )
        {
            return Err(error);
        }
        if let Some(rejection) =
            super::sensitive_path::argument_reference_rejection(name, arguments, &context.root)
        {
            return Err(rejection);
        }
        crate::minimal_loop::protected_paths::enforce_tool_mutation(
            &context.root,
            context.eval_events_path.as_deref(),
            name,
            arguments,
            &context.protected_paths,
        )?;
        super::allow_policy::authorize_current(
            name,
            arguments,
            &context.root,
            context.auto_approve,
            context.interactive_approval,
        )?;
        if name != "Read" {
            self.repeated_reads().note_non_read_call();
        }
        match name {
            "Bash" => {
                let mut command = required_string(arguments, "command")?.to_string();
                let answer = answer_in_tool(&command, call.bash_access, &context.root);
                // A relaxed command runs exactly as it was judged.
                let rewrites = !answer.is_relaxed();
                if let Some(normalization) = rewrites
                    .then(|| {
                        crate::tools::bash::strip_workspace_root_cd_prefix(&command, &context.root)
                    })
                    .flatten()
                {
                    eval_events::emit(
                        context.eval_events_path.as_deref(),
                        json!({
                            "event": "workspace_cd_stripped",
                            "original_prefix": eval_events::body_snippet(&normalization.original_prefix),
                            "normalized_command": eval_events::body_snippet(&normalization.normalized_command),
                        }),
                    );
                    command = normalization.normalized_command;
                }
                super::hidden_path::ensure_reference_allowed(
                    &context.root,
                    &command,
                    context.workspace_policy,
                )?;
                if let Some(normalization) = rewrites
                    .then(|| crate::tools::bash::normalize_inspect_command(&command, &context.root))
                    .flatten()
                {
                    eval_events::emit(
                        context.eval_events_path.as_deref(),
                        json!({
                            "event": "inspect_command_normalized",
                            "schema_version": "1",
                            "original": eval_events::body_snippet(&normalization.original),
                            "normalized": eval_events::body_snippet(&normalization.normalized),
                        }),
                    );
                }
                let spill = self.spill_handle();
                let store = spill.as_ref().map(|spill| spill.store());
                let rejection = match &answer {
                    BashAnswer::Relaxed => None,
                    BashAnswer::Refused(refusal) => {
                        Some(refusal.event_rejection(&command, &context.root))
                    }
                    BashAnswer::NotReadable { .. } => {
                        crate::tools::bash::path_confinement_rejection_with_allowed_read_dirs(
                            &command,
                            &context.root,
                            &store
                                .map(|store| store.allowed_read_dirs())
                                .unwrap_or_default(),
                        )
                    }
                };
                if let Some(rejection) = rejection {
                    emit_bash_path_confinement_rejected(context, &command, &rejection);
                }
                let configured = crate::config::bash_timeout::installed().limit();
                let terms = crate::tools::bash::CallTerms {
                    spill: store,
                    answer: &answer,
                    limit: CallLimit::within_step(configured, call.step_remaining),
                };
                let result = crate::tools::bash::run_with_terms(
                    &command,
                    &context.root,
                    context.offline,
                    is_cancelled,
                    is_force_cancelled,
                    terms,
                );
                if let (Ok(output), Some(spill)) = (&result, &spill) {
                    spill.store().note_bash_reinspect(
                        &command,
                        output.len(),
                        context.eval_events_path.as_deref(),
                    );
                }
                result
            }
            "Read" => {
                let container_scope = crate::tools::workspace_scope::is_container();
                let raw = required_string(arguments, "path")?;
                if container_scope {
                    let failure = super::read_missing::ReadFailureContext::capture(context, raw);
                    let prepared = crate::tools::workspace_scope::paths::prepare_read_in_session(
                        &context.root,
                        raw,
                        &saved_dirs,
                    )
                    .map_err(|error| failure.classify(error, None))?;
                    let start_line = optional_usize(arguments, "start_line");
                    let end_line = optional_usize(arguments, "end_line");
                    return crate::tools::read::run_container(
                        &context.root,
                        &prepared,
                        start_line,
                        end_line,
                    );
                }
                let failure = super::read_missing::ReadFailureContext::capture(context, raw);
                let PolicyCheckedPath { path, checked_root } = resolve_policy_checked_path(
                    context,
                    "Read",
                    raw,
                    PathResolution::Read(&failure),
                )?;
                let start_line = optional_usize(arguments, "start_line");
                let end_line = optional_usize(arguments, "end_line");
                let heading =
                    crate::tools::read::heading(&context.root, checked_root.as_deref(), &path);
                let decision = self
                    .repeated_reads()
                    .begin_read(&path, start_line, end_line, &heading);
                match decision {
                    ReadDecision::Unchanged(unchanged) => {
                        eval_events::emit(
                            context.eval_events_path.as_deref(),
                            json!({
                                "event": "tool_read_unchanged",
                                "schema_version": "1",
                                "path": unchanged.path,
                                "repeat_count": unchanged.repeat_count,
                                "identical_consecutive": unchanged.identical_consecutive,
                                "completion_candidate": unchanged.completion_candidate,
                                "compact_head_lines": COMPACT_HEAD_LINES,
                            }),
                        );
                        Ok(unchanged.response)
                    }
                    ReadDecision::Full(pending) => {
                        let output = crate::tools::read::run_checked_parts(
                            &context.root,
                            checked_root.as_deref(),
                            &path,
                            start_line,
                            end_line,
                            context.workspace_policy,
                        )
                        .map_err(|error| failure.classify(error, Some(&path)))?;
                        self.repeated_reads()
                            .record_full_read(pending, &output.body);
                        Ok(output.text())
                    }
                }
            }
            "Write" => {
                let container_scope = crate::tools::workspace_scope::is_container();
                let raw = required_string(arguments, "path")?;
                if container_scope {
                    let content = required_string(arguments, "content")?;
                    let prepared = crate::tools::workspace_scope::paths::prepare_write_edit(
                        &context.root,
                        raw,
                    )?;
                    let output =
                        crate::tools::write::run_container(&context.root, &prepared, content)?;
                    self.repeated_reads()
                        .note_successful_write(&prepared.resolved);
                    return Ok(output);
                }
                let path =
                    resolve_policy_checked_path(context, "Write", raw, PathResolution::Create)?
                        .path;
                let content = required_string(arguments, "content")?;
                let output = crate::tools::write::run(&context.root, &path, content)?;
                self.repeated_reads().note_successful_write(&path);
                Ok(output)
            }
            "Edit" => {
                let container_scope = crate::tools::workspace_scope::is_container();
                let raw = required_string(arguments, "path")?;
                if container_scope {
                    let prepared = crate::tools::workspace_scope::paths::prepare_write_edit(
                        &context.root,
                        raw,
                    )?;
                    if !prepared.resolved.exists() {
                        bail!(
                            "edit_path_missing: path does not exist: {raw}; read an existing file first, or create it with Write, then retry the Edit"
                        );
                    }
                    let old = required_string(arguments, "old_string")?;
                    let new = required_string(arguments, "new_string")?;
                    let replace_all = arguments
                        .get("replace_all")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let output = crate::tools::edit::run_container(
                        &context.root,
                        &prepared,
                        old,
                        new,
                        replace_all,
                    )?;
                    self.repeated_reads()
                        .note_successful_write(&prepared.resolved);
                    return Ok(output);
                }
                let normalized = normalize_path_arg(context, "Edit", raw, true)?;
                super::hidden_path::ensure_reference_allowed(
                    &context.root,
                    &normalized,
                    context.workspace_policy,
                )?;
                let path = resolve_policy_checked_path(
                    context,
                    "Edit",
                    &normalized,
                    PathResolution::Create,
                )?
                .path;
                // Issue #1236: a guessed Edit target that does not exist is an
                // ordinary, policy-allowed miss. Report it as recoverable so the
                // loop hands the model guidance instead of aborting the run; no
                // file is created here.
                if !path.exists() {
                    bail!(
                        "edit_path_missing: path does not exist: {normalized}; read an existing file first, or create it with Write, then retry the Edit using a workspace-relative path"
                    );
                }
                let old = required_string(arguments, "old_string")?;
                let new = required_string(arguments, "new_string")?;
                let replace_all = arguments
                    .get("replace_all")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let output = crate::tools::edit::run(&context.root, &path, old, new, replace_all)?;
                self.repeated_reads().note_successful_write(&path);
                if output.contains("edit_anchor_salvaged") {
                    emit_edit_anchor_salvaged(context, &normalized, &output);
                }
                Ok(output)
            }
            "Glob" => {
                let pattern = required_string(arguments, "pattern")?;
                let normalized = normalize_glob_arg(context, "Glob", pattern)?;
                crate::tools::glob::run(&context.root, &normalized, context.workspace_policy)
            }
            "Grep" => {
                let pattern = required_string(arguments, "pattern")?;
                let glob = arguments
                    .get("glob")
                    .and_then(Value::as_str)
                    .map(|glob| normalize_glob_arg(context, "Grep", glob))
                    .transpose()?;
                let case_sensitive = arguments
                    .get("case_sensitive")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                crate::tools::grep::run(
                    &context.root,
                    pattern,
                    glob.as_deref(),
                    case_sensitive,
                    context.workspace_policy,
                )
            }
            other => bail!("unknown tool: {other}"),
        }
    }

    fn repeated_reads(&self) -> MutexGuard<'_, RepeatedReadCache> {
        self.repeated_reads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Clone, Copy)]
enum PathResolution<'a> {
    Read(&'a super::read_missing::ReadFailureContext),
    Create,
}

/// A policy-checked path, and for a Read the canonical root its containment
/// check used (Issue #966), so the heading is made from the same pair.
struct PolicyCheckedPath {
    path: PathBuf,
    checked_root: Option<PathBuf>,
}

fn resolve_policy_checked_path(
    context: &ToolContext,
    tool: &str,
    raw: &str,
    resolution: PathResolution<'_>,
) -> anyhow::Result<PolicyCheckedPath> {
    // Issue #1305: Read needs an existing file, so a root-anchor salvage is
    // adopted only when it resolves inside the workspace. Write keeps its
    // create-salvage.
    let require_existing_salvage = matches!(resolution, PathResolution::Read(_));
    let mut normalized = normalize_path_arg(context, tool, raw, require_existing_salvage)?;
    if matches!(resolution, PathResolution::Read(_))
        && !context.root.join(&normalized).exists()
        && let Some(fallback) = required_path_suffix_fallback(&normalized, &context.expected_paths)
        && context.root.join(&fallback).exists()
    {
        emit_path_fallback_evaluated(
            context,
            tool,
            raw,
            "existing_required_path",
            true,
            Some(&fallback),
            Some(1),
        );
        normalized = fallback;
    }
    super::hidden_path::ensure_reference_allowed(
        &context.root,
        &normalized,
        context.workspace_policy,
    )?;
    let (path, checked_root) = match resolution {
        PathResolution::Read(failure) => {
            #[cfg(test)]
            super::read_missing::test_hook::after_path_selection(context, &normalized);
            let checked = resolve_existing_checked(&context.root, &normalized)
                .map_err(|error| failure.classify_lookup(error, &normalized))?;
            (checked.path, Some(checked.root))
        }
        PathResolution::Create => (resolve_for_create(&context.root, &normalized)?, None),
    };
    ensure_tool_path_allowed(&context.root, &path, context.workspace_policy)?;
    Ok(PolicyCheckedPath { path, checked_root })
}

fn normalize_path_arg(
    context: &ToolContext,
    tool: &str,
    raw: &str,
    require_existing_salvage: bool,
) -> anyhow::Result<String> {
    let normalization = if require_existing_salvage {
        normalize_workspace_path_for_existing_target(&context.root, raw)
    } else {
        normalize_workspace_path(&context.root, raw)
    };
    match normalization {
        Ok(Some(normalization)) => {
            match normalization.kind {
                WorkspacePathNormalizationKind::AbsoluteInsideWorkspace => {
                    emit_path_normalized(context, tool, raw, &normalization.relative);
                }
                WorkspacePathNormalizationKind::RootAnchorSalvage => {
                    emit_path_fallback_evaluated(
                        context,
                        tool,
                        raw,
                        "root_anchor",
                        true,
                        Some(&normalization.relative),
                        None,
                    );
                    emit_path_salvaged(context, tool, raw, &normalization.relative);
                }
                WorkspacePathNormalizationKind::MissingLeadingSlashRootAnchorSalvage => {
                    emit_path_malformed(context, tool, raw, true, Some(&normalization.relative));
                    emit_path_fallback_evaluated(
                        context,
                        tool,
                        raw,
                        "root_anchor",
                        true,
                        Some(&normalization.relative),
                        None,
                    );
                    emit_path_salvaged(context, tool, raw, &normalization.relative);
                }
            }
            Ok(normalization.relative)
        }
        Ok(None) => Ok(raw.to_string()),
        Err(err) => {
            if err
                .to_string()
                .contains("tool_args_path_near_root_corruption")
            {
                emit_path_near_root_corruption(context, tool, raw);
                return Err(err);
            }
            if err.to_string().contains("tool_args_path_malformed") {
                emit_path_malformed(context, tool, raw, false, None);
            }
            if std::path::Path::new(raw).is_absolute() && !context.expected_paths.is_empty() {
                emit_path_fallback_evaluated(context, tool, raw, "root_anchor", false, None, None);
                let candidate_count =
                    required_path_suffix_candidate_count(raw, &context.expected_paths);
                if let Some(normalized) =
                    required_path_suffix_fallback(raw, &context.expected_paths)
                {
                    emit_path_fallback_evaluated(
                        context,
                        tool,
                        raw,
                        "required_path",
                        true,
                        Some(&normalized),
                        Some(candidate_count),
                    );
                    return Ok(normalized);
                }
                let nearest = nearest_expected_path(raw, &context.expected_paths);
                emit_path_fallback_evaluated(
                    context,
                    tool,
                    raw,
                    "required_path",
                    false,
                    nearest.as_deref(),
                    Some(candidate_count),
                );
                if let Some(nearest) = nearest {
                    bail!(
                        "stale_absolute_path_recoverable: rejected absolute path `{raw}` outside current workspace root `{}`; use workspace-relative path `{nearest}`",
                        context.root.display()
                    );
                }
            }
            Err(err)
        }
    }
}

fn normalize_glob_arg(context: &ToolContext, tool: &str, raw: &str) -> anyhow::Result<String> {
    let normalized = match normalize_absolute_workspace_glob(&context.root, raw)? {
        Some(normalized) => {
            emit_path_normalized(context, tool, raw, &normalized);
            normalized
        }
        None => raw.to_string(),
    };
    super::hidden_path::ensure_reference_allowed(
        &context.root,
        &normalized,
        context.workspace_policy,
    )?;
    Ok(normalized)
}

fn emit_path_normalized(context: &ToolContext, tool: &str, original: &str, normalized: &str) {
    eval_events::emit(
        context.eval_events_path.as_deref(),
        json!({
            "event": "tool_args_path_normalized",
            "tool": tool,
            "original": original,
            "normalized": normalized,
        }),
    );
}

fn emit_path_salvaged(context: &ToolContext, tool: &str, original: &str, normalized: &str) {
    eval_events::emit(
        context.eval_events_path.as_deref(),
        json!({
            "event": "tool_args_path_salvaged",
            "tool": tool,
            "original": original,
            "normalized": normalized,
            "method": "root_anchor_last_two_components",
        }),
    );
}

fn emit_path_fallback_evaluated(
    context: &ToolContext,
    tool: &str,
    original: &str,
    method: &str,
    accepted: bool,
    normalized: Option<&str>,
    candidate_count: Option<usize>,
) {
    eval_events::emit(
        context.eval_events_path.as_deref(),
        json!({
            "event": "path_fallback_evaluated",
            "tool": tool,
            "original": original,
            "method": method,
            "accepted": accepted,
            "normalized": normalized.unwrap_or(""),
            "candidate_count": candidate_count,
        }),
    );
}

fn emit_path_malformed(
    context: &ToolContext,
    tool: &str,
    original: &str,
    accepted: bool,
    normalized: Option<&str>,
) {
    eval_events::emit(
        context.eval_events_path.as_deref(),
        json!({
            "event": "tool_args_path_malformed",
            "tool": tool,
            "original": original,
            "accepted": accepted,
            "normalized": normalized.unwrap_or(""),
            "kind": "missing_leading_slash_absolute",
        }),
    );
}

fn emit_path_near_root_corruption(context: &ToolContext, tool: &str, original: &str) {
    eval_events::emit(
        context.eval_events_path.as_deref(),
        json!({
            "event": "tool_args_path_near_root_corruption",
            "tool": tool,
            "original": original,
            "root": context.root.display().to_string(),
            "accepted": false,
        }),
    );
}

fn emit_bash_path_confinement_rejected(
    context: &ToolContext,
    command: &str,
    rejection: &crate::tools::bash::BashPathConfinementRejection,
) {
    let mut event = json!({
        "event": "bash_path_confinement_rejected",
        "schema_version": "1",
        "blocked": true,
        "reason": rejection.reason,
        "operation": rejection.operation,
        "command": eval_events::body_snippet(command),
        "path": rejection.path,
        "root": rejection.root,
        "nearest_relative": rejection.nearest_relative,
        "guidance": rejection.guidance,
    });
    super::placeholder_path::add_event_fields(&mut event, command);
    eval_events::emit(context.eval_events_path.as_deref(), event);
}

fn emit_edit_anchor_salvaged(context: &ToolContext, path: &str, output: &str) {
    eval_events::emit(
        context.eval_events_path.as_deref(),
        json!({
            "event": "edit_anchor_salvaged",
            "path": path,
            "method": "whitespace_normalized_unique_region",
            "result": eval_events::body_snippet(output),
        }),
    );
}

fn enforce_mode(name: &str, mode: ExecutionMode) -> anyhow::Result<()> {
    if mode == ExecutionMode::Plan && !matches!(name, "Read" | "Glob" | "Grep") {
        bail!("Plan mode allows only Read, Glob, and Grep");
    }
    Ok(())
}

fn required_path_suffix_fallback(raw: &str, expected_paths: &[String]) -> Option<String> {
    let matches = required_path_suffix_matches(raw, expected_paths);
    (matches.len() == 1).then(|| matches[0].clone())
}

fn required_path_suffix_candidate_count(raw: &str, expected_paths: &[String]) -> usize {
    required_path_suffix_matches(raw, expected_paths).len()
}

fn required_path_suffix_matches(raw: &str, expected_paths: &[String]) -> Vec<String> {
    if has_parent_component(raw) {
        return Vec::new();
    }
    let raw_components = path_components(raw);
    expected_paths
        .iter()
        .filter(|path| super::path_guard::validate_workspace_relative(path).is_ok())
        .filter(|path| {
            let expected_components = path_components(path);
            !expected_components.is_empty()
                && raw_components.len() >= expected_components.len()
                && raw_components[raw_components.len() - expected_components.len()..]
                    == expected_components
        })
        .cloned()
        .collect()
}

fn nearest_expected_path(raw: &str, expected_paths: &[String]) -> Option<String> {
    if has_parent_component(raw) {
        return None;
    }
    let raw_components = path_components(raw);
    expected_paths
        .iter()
        .filter(|path| super::path_guard::validate_workspace_relative(path).is_ok())
        .filter_map(|path| {
            let components = path_components(path);
            let shares_component = components.iter().any(|part| raw_components.contains(part));
            shares_component.then(|| (common_suffix_len(&raw_components, &components), path))
        })
        .max_by_key(|(suffix_len, _)| *suffix_len)
        .map(|(_, path)| path.clone())
}

fn common_suffix_len(left: &[String], right: &[String]) -> usize {
    left.iter()
        .rev()
        .zip(right.iter().rev())
        .take_while(|(left, right)| left == right)
        .count()
}

/// True when any component of `raw` is `..`. `path_components` drops it, so a
/// path that has one must never be salvaged or suggested from its remainder.
pub(super) fn has_parent_component(raw: &str) -> bool {
    std::path::Path::new(raw)
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
}

fn path_components(raw: &str) -> Vec<String> {
    std::path::Path::new(raw)
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(value) => Some(value.to_string_lossy().to_string()),
            _ => None,
        })
        .collect()
}

pub fn required_string<'a>(value: &'a Value, key: &str) -> anyhow::Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("missing string argument `{key}`"))
}

pub fn tool_error_kind(err: &anyhow::Error) -> &'static str {
    if super::read_missing::missing_read_path(err).is_some() {
        return "read_path_missing";
    }
    let message = err.to_string();
    if message.starts_with("missing string argument `") {
        "missing_arg"
    } else if message.contains("tool_args_path_near_root_corruption") {
        "tool_args_path_near_root_corruption"
    } else if message.contains("tool_args_path_malformed") {
        "tool_args_path_malformed"
    } else if message.contains("stale_absolute_path_recoverable") {
        "stale_absolute_path_recoverable"
    } else if message.starts_with("unknown tool:") {
        "unknown_tool"
    } else if message.starts_with("extension_tool_rejected:") {
        "extension_tool_rejected"
    } else if message.contains("bash_path_confinement_error") {
        "bash_path_confinement_error"
    } else if message.contains("path escapes workspace")
        || message.contains("path may not contain ..")
        || message.contains("absolute path is not allowed")
        || message.contains("path contains NUL byte")
        || message.contains("symlink_write_blocked")
    {
        "path_confinement_error"
    } else if message.contains("path_not_found_recoverable") {
        "path_not_found_recoverable"
    } else if message.contains("edit_path_missing") {
        "edit_path_missing"
    } else if message.contains("workspace_policy_blocked") {
        "workspace_policy_blocked"
    } else if message.contains("protected_path_mutation_rejected") {
        "protected_path_mutation_rejected"
    } else if message.contains("invalid glob pattern") {
        "invalid_glob"
    } else if message.contains("Is a directory") || message.contains("is a directory") {
        "read_directory"
    } else if super::bash::environment_listing_blocked_from_error(err) {
        // Issue #1662: by type only, and before the old class's text match.
        "environment_listing"
    } else if super::bash::dangerous_command_blocked_from_error(err)
        || message == super::bash::STRUCTURAL_BLOCKED_MESSAGE
    {
        "dangerous_command"
    } else if message.contains("command_timeout") {
        "command_timeout"
    } else if message.contains("command_aborted_by_user") {
        "command_aborted_by_user"
    } else if message.contains("verify_command_policy_error") {
        "verify_command_policy_error"
    } else if message.contains("edit_anchor_not_found") {
        "edit_anchor_not_found"
    } else if message.contains("edit_noop") {
        "edit_noop"
    } else if message.contains("edit_ambiguous_anchor") {
        "edit_ambiguous_anchor"
    } else if message.contains("edit_already_applied") {
        "edit_already_applied"
    } else if message.contains("not permitted by --allow") {
        "allow_policy_rejected"
    } else if message.contains("approval required") {
        "approval_required"
    } else {
        "tool_execution_error"
    }
}

pub fn recoverable_tool_error(err: &anyhow::Error) -> bool {
    if super::read_missing::missing_read_path(err).is_some() {
        return true;
    }
    if super::hidden_path::access_from_error(err).is_some() {
        return true;
    }
    // Issue #1325: a hidden build-output component is a typed refusal, so the
    // loop can return it to the model once instead of ending the run. The
    // other refusals that share the kind string (`workspace_policy_blocked`)
    // keep their own type and recoverability.
    if super::workspace_policy::hidden_component_from_error(err).is_some() {
        return true;
    }
    if super::sensitive_path::refusal_from_error(err).is_some() {
        return true;
    }
    // Issue #1657: a refused record path is typed; the kind string stays fatal.
    if super::workspace_scope::paths::is_record_refusal(err) {
        return true;
    }
    matches!(
        tool_error_kind(err),
        "missing_arg"
            | "unknown_tool"
            | "extension_tool_rejected"
            | "tool_args_path_near_root_corruption"
            | "tool_args_path_malformed"
            | "bash_path_confinement_error"
            | "stale_absolute_path_recoverable"
            | "path_not_found_recoverable"
            | "edit_path_missing"
            | "command_timeout"
            | "verify_command_policy_error"
            | "protected_path_mutation_rejected"
            | "invalid_glob"
            | "read_directory"
            | "edit_anchor_not_found"
            | "edit_noop"
            | "edit_ambiguous_anchor"
            | "edit_already_applied"
            | "allow_policy_rejected"
    )
}

pub fn missing_arg_name(err: &anyhow::Error) -> Option<String> {
    let message = err.to_string();
    let rest = message.strip_prefix("missing string argument `")?;
    Some(rest.split('`').next()?.to_string())
}

fn optional_usize(value: &Value, key: &str) -> Option<usize> {
    value.get(key).and_then(Value::as_u64).map(|n| n as usize)
}

fn default_tool_specs() -> Vec<ToolSpec> {
    let container = crate::tools::workspace_scope::is_container();
    let limit_secs = crate::config::bash_timeout::installed().secs();
    let absolute = if container {
        " Absolute paths are also allowed under --workspace-scope container."
    } else {
        ""
    };
    vec![
        spec(
            "Bash",
            &format!(
                "Run a local build/test/read-only shell command in the workspace. Under an explicit --allow policy, bash:verify never permits mutation; use Write or Edit instead, and Write creates parent directories automatically. A command is stopped after {limit_secs} seconds, or sooner when the step has less time left."
            ),
            json!({"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}),
        ),
        spec(
            "Read",
            &format!("Read a workspace-relative file path.{absolute}"),
            json!({"type":"object","properties":{"path":{"type":"string"},"start_line":{"type":"integer"},"end_line":{"type":"integer"}},"required":["path"]}),
        ),
        spec(
            "Write",
            &format!(
                "Write a workspace-relative file path. Parent directories are created automatically.{absolute}"
            ),
            json!({"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"]}),
        ),
        spec(
            "Edit",
            &format!("Replace an exact string in a workspace-relative file path.{absolute}"),
            json!({"type":"object","properties":{"path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"},"replace_all":{"type":"boolean"}},"required":["path","old_string","new_string"]}),
        ),
        spec(
            "Glob",
            "List files matching a workspace-relative glob pattern.",
            json!({"type":"object","properties":{"pattern":{"type":"string"}},"required":["pattern"]}),
        ),
        spec(
            "Grep",
            "Search text in workspace files.",
            json!({"type":"object","properties":{"pattern":{"type":"string"},"glob":{"type":"string"},"case_sensitive":{"type":"boolean"}},"required":["pattern"]}),
        ),
    ]
}

fn spec(name: &str, description: &str, parameters: Value) -> ToolSpec {
    ToolSpec {
        kind: "function".to_string(),
        function: FunctionSpec {
            name: name.to_string(),
            description: description.to_string(),
            parameters,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plan_act_tool_allowlist() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Plan,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        assert!(
            registry
                .execute("Write", &json!({"path":"a","content":"b"}), &context)
                .is_err()
        );
    }

    /// Issue #972: a declaration keeping Write does not reach past the mode or
    /// the allow policy, and a removed name is refused at execution.
    #[test]
    fn profile_allowlist_intersects_mode_and_allow_policy() {
        let dir = tempfile::tempdir().unwrap();
        let registry = ToolRegistry::with_profile_tools(
            Vec::new(),
            &["Read".to_string(), "Write".to_string()],
        )
        .unwrap();
        let names = registry
            .specs()
            .iter()
            .map(|spec| spec.function.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["Read", "Write"]);
        let context = |mode| ToolContext {
            root: dir.path().to_path_buf(),
            mode,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let write = json!({"path":"a.txt","content":"no"});

        let error = registry
            .execute("Write", &write, &context(ExecutionMode::Plan))
            .unwrap_err();
        assert!(error.to_string().contains("Plan mode"), "{error}");
        assert!(!dir.path().join("a.txt").exists());

        {
            let _policy = crate::tools::allow_policy::install(
                false,
                &[crate::tools::allow_policy::AllowTarget::Read],
            );
            let error = registry
                .execute("Write", &write, &context(ExecutionMode::Act))
                .unwrap_err();
            assert_eq!(tool_error_kind(&error), "allow_policy_rejected");
            assert!(!dir.path().join("a.txt").exists());
        }

        let mut protected = context(ExecutionMode::Act);
        protected.protected_paths = vec!["a.txt".to_string()];
        let error = registry.execute("Write", &write, &protected).unwrap_err();
        assert_eq!(tool_error_kind(&error), "protected_path_mutation_rejected");
        assert!(!dir.path().join("a.txt").exists());

        let error = registry
            .execute(
                "Bash",
                &json!({"command":"true"}),
                &context(ExecutionMode::Act),
            )
            .unwrap_err();
        assert_eq!(tool_error_kind(&error), "unknown_tool");
        assert!(recoverable_tool_error(&error));

        registry
            .execute("Write", &write, &context(ExecutionMode::Act))
            .unwrap();
        assert!(dir.path().join("a.txt").exists());
    }

    #[test]
    fn explicit_write_allowance_blocks_bash_before_execution() {
        let registry = ToolRegistry::default();
        assert!(
            registry.specs()[0]
                .function
                .description
                .contains("bash:verify never permits mutation")
        );
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("bash-ran");
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let _policy = crate::tools::allow_policy::install(
            false,
            &[crate::tools::allow_policy::AllowTarget::Write],
        );

        registry
            .execute(
                "Write",
                &json!({"path":"allowed.txt","content":"ok"}),
                &context,
            )
            .unwrap();
        let error = registry
            .execute(
                "Bash",
                &json!({"command": format!("touch {}", marker.display())}),
                &context,
            )
            .unwrap_err();

        assert_eq!(tool_error_kind(&error), "allow_policy_rejected");
        assert!(recoverable_tool_error(&error));
        assert!(
            error.to_string().contains("not permitted by --allow write"),
            "{error}"
        );
        assert!(error.to_string().contains("use Write"), "{error}");
        assert!(!marker.exists(), "disallowed Bash command executed");
    }

    #[test]
    fn write_parent_dir() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        registry
            .execute("Write", &json!({"path":"a/b.txt","content":"ok"}), &context)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a/b.txt")).unwrap(),
            "ok"
        );
    }

    #[test]
    fn repeated_unchanged_read_compacts_but_changed_file_returns_full_content() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let content = (1..=25)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        registry
            .execute(
                "Write",
                &json!({"path":"sample.txt","content":content}),
                &context,
            )
            .unwrap();

        let first = registry
            .execute("Read", &json!({"path":"sample.txt"}), &context)
            .unwrap();
        let second = registry
            .execute("Read", &json!({"path":"sample.txt"}), &context)
            .unwrap();

        assert!(first.contains("line 25"), "{first}");
        assert!(!first.contains("unchanged since"), "{first}");
        assert!(second.contains("unchanged since"), "{second}");
        assert!(
            second.contains("follows a successful write to this path"),
            "{second}"
        );
        // Issue #1658: a repeated Read no longer tells the model to finish.
        assert!(!second.contains("completion candidate"), "{second}");
        assert!(!second.contains("finish"), "{second}");
        assert!(second.contains("line 20"), "{second}");
        assert!(!second.contains("line 21"), "{second}");

        std::fs::write(dir.path().join("sample.txt"), "changed\nfull response").unwrap();
        let changed = registry
            .execute("Read", &json!({"path":"sample.txt"}), &context)
            .unwrap();
        assert!(changed.contains("changed\nfull response"), "{changed}");
        assert!(!changed.contains("unchanged since"), "{changed}");

        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains(r#""event":"tool_read_unchanged""#));
        assert!(event_text.contains(r#""identical_consecutive":true"#));
        assert!(event_text.contains(r#""completion_candidate":true"#));
    }

    #[test]
    fn failed_edit_does_not_make_repeated_read_a_completion_candidate() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("sample.txt"), "content").unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        registry
            .execute(
                "Edit",
                &json!({
                    "path":"sample.txt",
                    "old_string":"missing",
                    "new_string":"replacement"
                }),
                &context,
            )
            .unwrap_err();

        registry
            .execute("Read", &json!({"path":"sample.txt"}), &context)
            .unwrap();
        let repeated = registry
            .execute("Read", &json!({"path":"sample.txt"}), &context)
            .unwrap();

        assert!(repeated.contains("unchanged since"), "{repeated}");
        assert!(
            !repeated.contains("follows a successful write"),
            "{repeated}"
        );
    }

    #[test]
    fn normal_workspace_policy_blocks_anvil_metadata_write() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        let err = registry
            .execute(
                "Write",
                &json!({"path":".anvil/x","content":"no"}),
                &context,
            )
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "workspace_policy_blocked");
        assert!(!dir.path().join(".anvil/x").exists());
    }

    #[test]
    fn normal_workspace_policy_blocks_git_metadata_edit() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join(".git/config"), "old").unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        let err = registry
            .execute(
                "Edit",
                &json!({"path":".git/config","old_string":"old","new_string":"new"}),
                &context,
            )
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "workspace_policy_blocked");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".git/config")).unwrap(),
            "old"
        );
    }

    #[test]
    fn edit_anchor_salvage_emits_telemetry() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        std::fs::write(dir.path().join("a.txt"), "const  x = 1;\n").unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        let output = registry
            .execute(
                "Edit",
                &json!({"path":"a.txt","old_string":"const x = 1;","new_string":"const x = 2;"}),
                &context,
            )
            .unwrap();

        assert!(output.contains("edit_anchor_salvaged"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "const x = 2;\n"
        );
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains(r#""event":"edit_anchor_salvaged""#));
        assert!(event_text.contains(r#""path":"a.txt""#));
    }

    #[test]
    fn absolute_internal_write_is_normalized_and_audited() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let absolute = dir.path().join("src/app/page.tsx");

        registry
            .execute(
                "Write",
                &json!({"path": absolute.display().to_string(), "content":"ok"}),
                &context,
            )
            .unwrap();

        assert_eq!(std::fs::read_to_string(&absolute).unwrap(), "ok");
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains(r#""event":"tool_args_path_normalized""#));
        assert!(event_text.contains(r#""tool":"Write""#));
        assert!(event_text.contains(r#""normalized":"src/app/page.tsx""#));
    }

    #[test]
    fn root_anchor_absolute_write_is_salvaged_and_audited() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let root = dir
            .path()
            .join("localwork/commandagent_mvp/01/test0708_013");
        std::fs::create_dir_all(&root).unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: root.clone(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let raw = dir
            .path()
            .join("share/work/commandagent_mvp/01/test0708_013/package.json");

        registry
            .execute(
                "Write",
                &json!({"path": raw.display().to_string(), "content":"{}"}),
                &context,
            )
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(root.join("package.json")).unwrap(),
            "{}"
        );
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains(r#""event":"tool_args_path_salvaged""#));
        assert!(event_text.contains(r#""tool":"Write""#));
        assert!(event_text.contains(r#""normalized":"package.json""#));
        assert!(event_text.contains(r#""method":"root_anchor_last_two_components""#));
    }

    /// Container scope over a workspace in a fresh temp dir.
    fn container_scope_fixture() -> (
        crate::tools::os_sandbox::SandboxTestState,
        tempfile::TempDir,
        std::path::PathBuf,
        crate::tools::workspace_scope::ScopeGuard,
    ) {
        let (sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let guard = crate::tools::workspace_scope::install_for_test(
            true,
            &root,
            &base.join("home"),
            &base.join("home/state"),
            None,
            &base.join("spill"),
        );
        (sandbox, dir, root, guard)
    }

    /// One Bash call with the answer the loop would pass.
    fn bash_with_access(
        command: &str,
        context: &ToolContext,
        access: Option<&BashDecision>,
    ) -> anyhow::Result<String> {
        CallRegistry {
            registry: &ToolRegistry::default(),
            budget: None,
            bash_access: None,
            step_remaining: Duration::MAX,
        }
        .with_bash_access(access)
        .execute_with_cancel(
            "Bash",
            &json!({"command": command}),
            context,
            || false,
            || false,
        )
    }

    fn decided(command: &str, root: &std::path::Path) -> BashDecision {
        crate::tools::workspace_scope::bash_decision::decide_in_scope(command, root, &[], true)
    }

    #[test]
    fn container_bash_uses_the_passed_answer_only_for_its_exact_text() {
        let (_sandbox, dir, root, _guard) = container_scope_fixture();
        let events = dir.path().join("events.jsonl");
        let context = issue1305_context(&root, Some(events.clone()));
        let outside = root.parent().unwrap().join("outside.txt");
        let command = format!(
            "cd {} && echo built > {}",
            root.display(),
            outside.display()
        );
        let access = decided(&command, &root);
        assert_eq!(access.answer, BashAnswer::Relaxed);

        // The text runs as it was judged: no rewrite is made or reported.
        bash_with_access(&command, &context, Some(&access)).unwrap();
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "built\n");
        let text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(!text.contains("workspace_cd_stripped"), "{text}");
        std::fs::remove_file(&outside).unwrap();

        let changed = format!("{command} ");
        for (command, access) in [(&command, None), (&changed, Some(&access))] {
            let error = bash_with_access(command, &context, access).unwrap_err();
            assert_eq!(tool_error_kind(&error), "bash_path_confinement_error");
            assert!(!outside.exists());
        }
        // Another thread has no scope, so the same answer relaxes nothing.
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    assert_eq!(
                        answer_in_tool(&command, Some(&access), &root),
                        BashAnswer::UNDECIDED
                    );
                })
                .join()
                .unwrap();
        });
    }

    /// A command that is not readable is rewritten like any other.
    #[test]
    fn container_bash_keeps_the_rewrites_of_a_command_that_is_not_readable() {
        let (_sandbox, dir, root, guard) = container_scope_fixture();
        let command = format!("cd {} && sh -c 'echo ok'", root.display());
        let access = decided(&command, &root);
        assert!(matches!(access.answer, BashAnswer::NotReadable { .. }));
        let run = |name: &str, access: Option<&BashDecision>| {
            let events = dir.path().join(name);
            let context = issue1305_context(&root, Some(events.clone()));
            let output = bash_with_access(&command, &context, access).unwrap();
            assert!(output.contains("ok"), "{output}");
            let text = std::fs::read_to_string(events).unwrap();
            let line = text
                .lines()
                .find(|line| line.contains("workspace_cd_stripped"))
                .expect("rewrite event");
            let mut event: Value = serde_json::from_str(line).unwrap();
            let fields = event.as_object_mut().unwrap();
            fields.retain(|name, _| name.contains("command"));
            assert!(!fields.is_empty(), "{line}");
            event
        };
        let with = run("with.jsonl", Some(&access));
        drop(guard);
        assert_eq!(with, run("without.jsonl", None));
    }

    #[test]
    fn container_bash_refusals_that_need_no_reading_hold_in_a_direct_call() {
        let (_sandbox, dir, root, _guard) = container_scope_fixture();
        let events = dir.path().join("events.jsonl");
        let context = issue1305_context(&root, Some(events.clone()));
        for command in [
            "echo a | xargs rm -f",
            "rm -r .",
            "chmod 700 .",
            "if true; then chmod 700 .; fi",
        ] {
            let error = ToolRegistry::default()
                .execute("Bash", &json!({"command": command}), &context)
                .unwrap_err();
            assert_eq!(tool_error_kind(&error), "bash_path_confinement_error");
            let BashAnswer::Refused(refusal) = decided(command, &root).answer else {
                panic!("{command} must be refused");
            };
            assert_eq!(error.to_string(), refusal.message);
        }
        let text = std::fs::read_to_string(&events).unwrap();
        assert_eq!(text.matches("bash_path_confinement_rejected").count(), 4);
        // These are refused before the answer counts, with their own kinds.
        for (command, kind) in [
            ("chmod -R 777 .", "dangerous_command"),
            ("cat .env", "workspace_policy_blocked"),
            ("cat /root/.ssh/id_rsa", "workspace_policy_blocked"),
        ] {
            let error = ToolRegistry::default()
                .execute("Bash", &json!({"command": command}), &context)
                .unwrap_err();
            assert_eq!(tool_error_kind(&error), kind, "{command}: {error:#}");
        }
    }

    /// Broad listings keep their rewrite, its event and its output.
    #[test]
    fn container_bash_keeps_the_bounded_listings_of_the_workspace() {
        let (_sandbox, dir, root, guard) = container_scope_fixture();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/x.txt"), "x marks\n").unwrap();
        let commands = [
            format!("cd {} && grep -rn x .", root.display()),
            "ls -R".to_string(),
            "find .".to_string(),
            "du -a .".to_string(),
        ];
        let run = |command: &str, access: Option<&BashDecision>| {
            let events = dir.path().join("listing.jsonl");
            let _ = std::fs::remove_file(&events);
            let context = issue1305_context(&root, Some(events.clone()));
            let output = bash_with_access(command, &context, access).unwrap();
            let output: Vec<String> = output
                .lines()
                .filter(|line| !line.starts_with("elapsed_ms"))
                .map(str::to_string)
                .collect();
            let text = std::fs::read_to_string(events).unwrap();
            let rewrite = text
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .find(|event| event["event"] == "inspect_command_normalized")
                .expect("rewrite event");
            (output, rewrite["normalized"].clone())
        };
        let with: Vec<_> = commands
            .iter()
            .map(|command| {
                let access = decided(command, &root);
                assert!(
                    matches!(access.answer, BashAnswer::NotReadable { .. }),
                    "{command}"
                );
                run(command, Some(&access))
            })
            .collect();
        drop(guard);
        for (command, with) in commands.iter().zip(with) {
            assert_eq!(with, run(command, None), "{command}");
        }
    }

    /// The saved output of the session stays readable and read-only.
    #[test]
    fn container_bash_reads_and_never_writes_saved_output() {
        use crate::tools::output_spill::{SpillSave, SpillStore, StreamKind};
        let (_sandbox, dir, root, _guard) = container_scope_fixture();
        let store = SpillStore::with_root(
            &dir.path().canonicalize().unwrap().join("spill"),
            "scope",
            false,
            std::time::SystemTime::now(),
            None,
        );
        let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "saved text\n") else {
            panic!("save");
        };
        let registry = ToolRegistry::default();
        registry.set_spill_handle(store.handle());
        let context = issue1305_context(&root, None);
        let run = |command: &str| {
            let dirs = store.allowed_read_dirs();
            let access = crate::tools::workspace_scope::bash_decision::decide_in_scope(
                command, &root, &dirs, true,
            );
            assert!(!access.answer.is_relaxed(), "{command}");
            CallRegistry {
                registry: &registry,
                budget: None,
                bash_access: Some(&access),
                step_remaining: Duration::MAX,
            }
            .execute_with_cancel(
                "Bash",
                &json!({"command": command}),
                &context,
                || false,
                || false,
            )
        };
        let path = saved.path.display();
        assert!(run(&format!("cat {path}")).unwrap().contains("saved text"));
        let error = run(&format!("echo x > {path}")).unwrap_err();
        assert_eq!(tool_error_kind(&error), "bash_path_confinement_error");
        assert_eq!(
            std::fs::read_to_string(&saved.path).unwrap(),
            "saved text\n"
        );
    }

    #[test]
    fn container_bash_keeps_the_other_refusals_of_a_relaxed_command() {
        let (_sandbox, _dir, root, _guard) = container_scope_fixture();
        let mut offline = issue1305_context(&root, None);
        offline.offline = true;
        let mut protected = issue1305_context(&root, None);
        protected.protected_paths = vec!["package.json".to_string()];
        let mut plan = issue1305_context(&root, None);
        plan.mode = ExecutionMode::Plan;
        let plain = issue1305_context(&root, None);
        let mut kinds = Vec::new();
        for (command, context) in [
            ("curl https://example.com/a", &offline),
            ("npm install", &offline),
            ("touch package.json", &protected),
            ("touch a.txt", &plan),
        ] {
            let access = decided(command, &root);
            assert_eq!(access.answer, BashAnswer::Relaxed, "{command}");
            let with = bash_with_access(command, context, Some(&access)).unwrap_err();
            let without = bash_with_access(command, context, None).unwrap_err();
            assert_eq!(with.to_string(), without.to_string(), "{command}");
            assert_eq!(tool_error_kind(&with), tool_error_kind(&without));
            kinds.push(tool_error_kind(&with));
        }
        let access = decided("touch a.txt", &root);
        assert_eq!(access.answer, BashAnswer::Relaxed);
        let _read_only = crate::tools::allow_policy::install(
            false,
            &[crate::tools::allow_policy::AllowTarget::Read],
        );
        let error = bash_with_access("touch a.txt", &plain, Some(&access)).unwrap_err();
        assert_eq!(tool_error_kind(&error), "allow_policy_rejected");
        assert_eq!(kinds.len(), 4);
        assert!(!root.join("a.txt").exists());
    }

    fn issue1305_context(
        root: &std::path::Path,
        events: Option<std::path::PathBuf>,
    ) -> ToolContext {
        ToolContext {
            root: root.to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: events,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        }
    }

    /// Issue #1305: a depth-2 root that can be created, standing in for the
    /// `/testbed` root the report used. Its last two components are the anchor.
    fn issue1305_depth_two_root(dir: &std::path::Path) -> std::path::PathBuf {
        let root = dir.join("envs/testbed");
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// Issue #1305 AC4: a nonexistent salvage candidate is refused as a
    /// recoverable confinement error and nothing is reported as salvaged.
    #[test]
    fn read_rejects_nonexistent_root_anchor_salvage_as_confinement_error() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let root = issue1305_depth_two_root(dir.path());
        let events = dir.path().join("events.jsonl");
        let context = issue1305_context(&root, Some(events.clone()));
        let raw = "/opt/miniconda3/envs/testbed/lib/python3.9/site-packages/matplotlib/ticker.py";

        let err = registry
            .execute("Read", &json!({"path": raw}), &context)
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "path_confinement_error", "{err:#}");
        assert!(
            crate::tools::path_guard::recoverable_workspace_path_rejection(&err),
            "{err:#}"
        );
        assert!(!recoverable_tool_error(&err), "{err:#}");
        assert!(!root.join("lib").exists());
        let event_text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(
            !event_text.contains(r#""event":"tool_args_path_salvaged""#),
            "{event_text}"
        );
    }

    /// Issue #1305 AC5: a missing leading slash with a nonexistent candidate
    /// keeps the recoverable malformed refusal instead of a fabricated path.
    #[test]
    fn read_rejects_nonexistent_missing_leading_slash_salvage_as_malformed() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let root = issue1305_depth_two_root(dir.path());
        let events = dir.path().join("events.jsonl");
        let context = issue1305_context(&root, Some(events.clone()));
        let raw = "Users/user/opt/envs/testbed/lib/x.py";

        let err = registry
            .execute("Read", &json!({"path": raw}), &context)
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "tool_args_path_malformed", "{err:#}");
        assert!(recoverable_tool_error(&err), "{err:#}");
        assert!(!root.join("lib").exists());
        let event_text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(
            event_text.contains(r#""event":"tool_args_path_malformed""#),
            "{event_text}"
        );
        assert!(event_text.contains(r#""accepted":false"#), "{event_text}");
        assert!(
            !event_text.contains(r#""event":"tool_args_path_salvaged""#),
            "{event_text}"
        );
    }

    /// Issue #1305 AC6: a candidate that resolves through a symlink to the
    /// outside is refused identically whether the outside target exists, is
    /// absent, broken, or circular. `Path::exists()` would make the present
    /// case differ, which is the existence oracle this pins against.
    #[cfg(unix)]
    #[test]
    fn read_salvage_rejects_symlink_escape_without_existence_oracle() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let root = issue1305_depth_two_root(dir.path());
        let events = dir.path().join("events.jsonl");
        let context = issue1305_context(&root, Some(events.clone()));
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("payload.txt"), "outside secret").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("present")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("nothing"), root.join("absent")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("nothing/deeper"), root.join("broken")).unwrap();
        std::os::unix::fs::symlink(root.join("circular"), root.join("circular")).unwrap();

        let mut messages = Vec::new();
        for link in ["present", "absent", "broken", "circular"] {
            let raw = format!("/opt/envs/testbed/{link}/payload.txt");
            let err = registry
                .execute("Read", &json!({"path": raw}), &context)
                .unwrap_err();
            assert_eq!(
                tool_error_kind(&err),
                "path_confinement_error",
                "{link}: {err:#}"
            );
            assert!(
                crate::tools::path_guard::recoverable_workspace_path_rejection(&err),
                "{link}: {err:#}"
            );
            messages.push(err.to_string());
        }
        assert!(
            messages.windows(2).all(|pair| pair[0] == pair[1]),
            "{messages:?}"
        );
        let event_text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(
            !event_text.contains(r#""event":"tool_args_path_salvaged""#),
            "{event_text}"
        );
        assert!(!event_text.contains("outside secret"), "{event_text}");
    }

    /// Issue #1305 AC8: `Edit` also requires a resolvable salvage candidate;
    /// the nonexistent one is refused and nothing is created.
    #[test]
    fn edit_rejects_nonexistent_root_anchor_salvage_as_confinement_error() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let root = issue1305_depth_two_root(dir.path());
        let events = dir.path().join("events.jsonl");
        let context = issue1305_context(&root, Some(events.clone()));
        let raw = "/opt/miniconda3/envs/testbed/lib/x.py";

        let err = registry
            .execute(
                "Edit",
                &json!({"path": raw, "old_string": "a", "new_string": "b"}),
                &context,
            )
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "path_confinement_error", "{err:#}");
        assert!(
            crate::tools::path_guard::recoverable_workspace_path_rejection(&err),
            "{err:#}"
        );
        assert!(!root.join("lib").exists());
        assert!(!root.join("lib/x.py").exists());
        let event_text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(
            !event_text.contains(r#""event":"tool_args_path_salvaged""#),
            "{event_text}"
        );
    }

    #[test]
    fn stale_absolute_write_falls_back_to_unique_expected_path_suffix() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("current/workspace");
        std::fs::create_dir_all(&root).unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: root.clone(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: vec!["package.json".to_string(), "src/app/page.tsx".to_string()],
            protected_paths: Vec::new(),
        };
        let raw = "/Users/example/share/work/old-run/package.json";

        registry
            .execute("Write", &json!({"path": raw, "content": "{}"}), &context)
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(root.join("package.json")).unwrap(),
            "{}"
        );
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains(r#""event":"path_fallback_evaluated""#));
        assert!(event_text.contains(r#""method":"root_anchor""#));
        assert!(event_text.contains(r#""accepted":false"#));
        assert!(event_text.contains(r#""method":"required_path""#));
        assert!(event_text.contains(r#""accepted":true"#));
        assert!(event_text.contains(r#""normalized":"package.json""#));
    }

    #[test]
    fn nonexistent_relative_read_falls_back_to_unique_existing_expected_suffix() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("lib")).unwrap();
        std::fs::write(
            dir.path().join("lib/label.mjs"),
            "export const label = 'ok';\n",
        )
        .unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: vec!["lib/label.mjs".to_string()],
            protected_paths: Vec::new(),
        };

        let output = registry
            .execute("Read", &json!({"path":"app/lib/label.mjs"}), &context)
            .unwrap();

        assert!(output.contains("export const label"));
        let events = std::fs::read_to_string(events).unwrap();
        assert!(events.contains(r#""method":"existing_required_path""#));
        assert!(events.contains(r#""normalized":"lib/label.mjs""#));
    }

    #[test]
    fn stale_absolute_write_rejection_names_current_root_and_nearest_expected_path() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("current/workspace");
        std::fs::create_dir_all(&root).unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: root.clone(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: vec!["src/app/page.tsx".to_string()],
            protected_paths: Vec::new(),
        };
        let raw = "/Users/example/share/work/old-run/src/app/layout.tsx";

        let err = registry
            .execute("Write", &json!({"path": raw, "content": "no"}), &context)
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "stale_absolute_path_recoverable");
        assert!(recoverable_tool_error(&err));
        let message = err.to_string();
        assert!(message.contains(&root.display().to_string()), "{message}");
        assert!(message.contains("src/app/page.tsx"), "{message}");
        assert!(!root.join("src/app/layout.tsx").exists());
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains(r#""method":"root_anchor""#));
        assert!(event_text.contains(r#""method":"required_path""#));
        assert!(event_text.contains(r#""accepted":false"#));
        assert!(event_text.contains(r#""normalized":"src/app/page.tsx""#));
    }

    fn path_hint_cases() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../tests/corpus/apps/issue697-path-hint/fixtures/cases.json"
        ))
        .unwrap()
    }

    fn path_hint_expected(case: &serde_json::Value) -> Vec<String> {
        case["expected_paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path.as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn nearest_expected_path_matches_issue697_path_hint_cases() {
        for (name, case) in path_hint_cases().as_object().unwrap() {
            let raw = case["raw"].as_str().unwrap();
            let expected = path_hint_expected(case);
            assert_eq!(
                nearest_expected_path(raw, &expected).as_deref(),
                case["advice"].as_str(),
                "{name}"
            );
        }
    }

    #[test]
    fn zero_overlap_expected_paths_keep_the_original_write_refusal() {
        let registry = ToolRegistry::default();
        for (name, case) in path_hint_cases().as_object().unwrap() {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("current/workspace");
            std::fs::create_dir_all(&root).unwrap();
            let mut expected_paths = path_hint_expected(case);
            if expected_paths.is_empty() {
                expected_paths.push("unrelated/file.txt".to_string());
            }
            let context = ToolContext {
                root: root.clone(),
                mode: ExecutionMode::Act,
                auto_approve: true,
                interactive_approval: false,
                offline: false,
                workspace_policy: WorkspacePolicy::NormalTask,
                eval_events_path: None,
                expected_paths,
                protected_paths: Vec::new(),
            };
            let raw = case["raw"].as_str().unwrap();

            let err = registry
                .execute("Write", &json!({"path": raw, "content": "no"}), &context)
                .unwrap_err();

            let message = err.to_string();
            assert_eq!(
                tool_error_kind(&err),
                case["denial"].as_str().unwrap(),
                "{name}: {message}"
            );
            match case["advice"].as_str() {
                Some(advice) => assert!(
                    message.contains(&format!("use workspace-relative path `{advice}`")),
                    "{name}: {message}"
                ),
                None => assert!(
                    !message.contains("use workspace-relative path `"),
                    "{name}: {message}"
                ),
            }
            let written = std::fs::read_dir(&root).unwrap().count();
            assert_eq!(written, 0, "{name}: workspace must stay untouched");
        }
    }

    #[test]
    fn near_root_digit_variance_write_rejects_without_expected_path_salvage() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let root = dir
            .path()
            .join("localwork/commandagent_mvp/01/test0710_camp_002");
        std::fs::create_dir_all(&root).unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: root.clone(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: vec!["src/app/page.tsx".to_string()],
            protected_paths: Vec::new(),
        };
        let raw = dir
            .path()
            .join("localwork/commandagent_mvp/01/test0710_camp_001/src/app/page.tsx");

        let err = registry
            .execute(
                "Write",
                &json!({"path": raw.display().to_string(), "content":"no"}),
                &context,
            )
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "tool_args_path_near_root_corruption");
        assert!(recoverable_tool_error(&err));
        let message = err.to_string();
        assert!(message.contains(&root.display().to_string()), "{message}");
        assert!(!root.join("src/app/page.tsx").exists());
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains(r#""event":"tool_args_path_near_root_corruption""#));
        assert!(event_text.contains(r#""accepted":false"#));
        assert!(!event_text.contains(r#""method":"required_path""#));
    }

    #[test]
    fn missing_leading_slash_write_is_malformed_then_root_anchor_salvaged() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let root = dir
            .path()
            .join("localwork/commandagent_mvp/01/test0709_camp_003");
        std::fs::create_dir_all(&root).unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: root.clone(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let raw = "Users/maenokota/share/work/localwork/commandagent_mvp/01/test0709_camp_003/src/app/page.tsx";

        registry
            .execute("Write", &json!({"path": raw, "content":"ok"}), &context)
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(root.join("src/app/page.tsx")).unwrap(),
            "ok"
        );
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains(r#""event":"tool_args_path_malformed""#));
        assert!(event_text.contains(r#""accepted":true"#));
        assert!(event_text.contains(r#""event":"tool_args_path_salvaged""#));
        assert!(event_text.contains(r#""normalized":"src/app/page.tsx""#));
    }

    #[test]
    fn missing_leading_slash_write_without_anchor_is_rejected_as_malformed() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let root = dir
            .path()
            .join("localwork/commandagent_mvp/01/test0709_camp_003");
        std::fs::create_dir_all(&root).unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root,
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let raw = "Users/maenokota/share/work/other-run/src/App.js";

        let err = registry
            .execute("Write", &json!({"path": raw, "content":"no"}), &context)
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "tool_args_path_malformed");
        assert!(recoverable_tool_error(&err));
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains(r#""event":"tool_args_path_malformed""#));
        assert!(event_text.contains(r#""accepted":false"#));
    }

    #[test]
    fn absolute_outside_write_is_rejected_as_path_confinement() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let outside_path = outside.path().join("escape.txt");

        let err = registry
            .execute(
                "Write",
                &json!({"path": outside_path.display().to_string(), "content":"no"}),
                &context,
            )
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "path_confinement_error");
        assert!(err.to_string().contains("use workspace-relative paths"));
        assert!(!outside_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn absolute_internal_write_through_symlink_escape_is_rejected() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("out")).unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let raw = dir.path().join("out/escape.txt");

        let err = registry
            .execute(
                "Write",
                &json!({"path": raw.display().to_string(), "content":"no"}),
                &context,
            )
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "path_confinement_error");
        assert!(!outside.path().join("escape.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn write_rejects_target_symlink_to_outside() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("escape.txt"), "outside").unwrap();
        std::os::unix::fs::symlink(outside.path().join("escape.txt"), dir.path().join("file"))
            .unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        let err = registry
            .execute("Write", &json!({"path":"file","content":"no"}), &context)
            .unwrap_err();

        assert!(err.to_string().contains("symlink_write_blocked"), "{err}");
        assert_eq!(
            std::fs::read_to_string(outside.path().join("escape.txt")).unwrap(),
            "outside"
        );
    }

    #[cfg(unix)]
    #[test]
    fn edit_rejects_target_symlink_to_outside_before_read() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("escape.txt"), "old").unwrap();
        std::os::unix::fs::symlink(outside.path().join("escape.txt"), dir.path().join("file"))
            .unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        let err = registry
            .execute(
                "Edit",
                &json!({"path":"file","old_string":"old","new_string":"new"}),
                &context,
            )
            .unwrap_err();

        assert!(err.to_string().contains("symlink_write_blocked"), "{err}");
        assert_eq!(
            std::fs::read_to_string(outside.path().join("escape.txt")).unwrap(),
            "old"
        );
    }

    #[test]
    fn relative_write_behavior_does_not_emit_normalization_event() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        let output = registry
            .execute(
                "Write",
                &json!({"path":"notes/new.md","content":"ok"}),
                &context,
            )
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(dir.path().join("notes/new.md")).unwrap(),
            "ok"
        );
        assert_eq!(
            output,
            format!(
                "wrote {}",
                dir.path()
                    .canonicalize()
                    .unwrap()
                    .join("notes/new.md")
                    .display()
            )
        );
        assert!(
            !events.exists(),
            "relative paths must not be rewritten or audited as normalized"
        );
    }

    #[test]
    fn dot_dot_traversal_still_rejected() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        let err = registry
            .execute(
                "Write",
                &json!({"path":"safe/../escape.txt","content":"no"}),
                &context,
            )
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "path_confinement_error");
        assert!(err.to_string().contains("use workspace-relative paths"));
        assert!(!dir.path().join("escape.txt").exists());
    }

    #[test]
    fn dangerous_command() {
        assert!(crate::tools::bash::blocked_reason("rm -rf /", false).is_some());
    }

    /// Issue #1662: the tool's refusal of an environment listing has its own
    /// kind, and a text that only reads like it does not.
    #[test]
    fn the_listing_refusal_has_its_own_kind() {
        let listing = anyhow::Error::new(crate::tools::bash::EnvironmentListingBlocked);
        assert_eq!(tool_error_kind(&listing), "environment_listing");
        let quoted = anyhow::anyhow!("environment_listing: dangerous command blocked");
        assert_ne!(tool_error_kind(&quoted), "environment_listing");
    }

    /// Issue #1238: only the host's own refusal classifies as `dangerous_command`.
    /// An error that merely contains the phrase, quoted from model text, stays
    /// its own kind, so a forged message cannot be treated as a refusal.
    #[test]
    fn only_the_host_refusal_classifies_as_dangerous_command() {
        let real = anyhow::Error::new(crate::tools::bash::DangerousCommandBlocked);
        assert_eq!(tool_error_kind(&real), "dangerous_command");
        // The loop recovers this refusal through its own typed cap path, so the
        // generic predicate stays false and is not the thing that classifies it.
        assert!(!recoverable_tool_error(&real));

        for forged in [
            "workspace_policy_blocked: `dangerous command blocked` is a protected credential path",
            "path escapes workspace: dangerous command blocked.txt",
            "symlink_write_blocked: refusing to write through dangerous command blocked.txt",
        ] {
            let err = anyhow::anyhow!("{forged}");
            assert_ne!(tool_error_kind(&err), "dangerous_command", "{forged}");
            assert!(!recoverable_tool_error(&err), "{forged}");
        }
    }

    #[test]
    fn bash_rejects_absolute_path_outside_workspace_with_feedback_and_telemetry() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let root = dir
            .path()
            .join("localwork/commandagent_mvp/01/test0709_camp_003");
        std::fs::create_dir_all(&root).unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: root.clone(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let command =
            "ls /Users/maenokota/share/work/localwork/commandagent_mvp/01/test0709_camp_003";

        let err = registry
            .execute("Bash", &json!({"command": command}), &context)
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "bash_path_confinement_error");
        assert!(recoverable_tool_error(&err));
        let message = err.to_string();
        assert!(message.contains(&root.display().to_string()), "{message}");
        assert!(message.contains("test0709_camp_003"), "{message}");
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains(r#""event":"bash_path_confinement_rejected""#));
    }

    #[test]
    fn bash_strips_workspace_root_cd_prefix_and_records_event() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: root.clone(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let command = format!("cd '{}' && printf data6-ok > output.txt", root.display());

        let output = registry
            .execute("Bash", &json!({"command": command}), &context)
            .unwrap();

        assert!(output.contains("outcome: Success"), "{output}");
        assert_eq!(
            std::fs::read_to_string(root.join("output.txt")).unwrap(),
            "data6-ok"
        );
        let event_text = std::fs::read_to_string(events).unwrap();
        let event: Value = event_text
            .lines()
            .find(|line| line.contains(r#""event":"workspace_cd_stripped""#))
            .map(|line| serde_json::from_str(line).unwrap())
            .expect("workspace_cd_stripped event");
        let expected_prefix = format!("cd '{}' &&", root.display());
        assert_eq!(
            event.get("original_prefix").and_then(Value::as_str),
            Some(expected_prefix.as_str())
        );
        assert_eq!(
            event.get("normalized_command").and_then(Value::as_str),
            Some("printf data6-ok > output.txt")
        );
    }

    #[test]
    fn bash_keeps_outside_root_cd_rejected_with_relative_retry_guidance() {
        let registry = ToolRegistry::default();
        let fixture_parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        std::fs::create_dir_all(&fixture_parent).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("registry-outside-root-")
            .tempdir_in(fixture_parent)
            .unwrap();
        let root = dir.path().join("workspace");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: root.clone(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let command = format!("cd '{}' && printf forbidden", outside.display());

        let err = registry
            .execute("Bash", &json!({"command": command}), &context)
            .unwrap_err();

        assert_eq!(tool_error_kind(&err), "bash_path_confinement_error");
        assert!(recoverable_tool_error(&err));
        assert!(
            err.to_string()
                .contains("workspace相対で再実行せよ: outside"),
            "{err}"
        );
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains(r#""event":"bash_path_confinement_rejected""#));
        assert!(event_text.contains(r#""nearest_relative":"outside""#));
        assert!(event_text.contains(r#""guidance":"workspace相対で再実行せよ: outside""#));
        assert!(!event_text.contains(r#""event":"workspace_cd_stripped""#));
    }

    #[test]
    fn bash_normalized_inspection_command_emits_eval_event() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        std::fs::write(dir.path().join("src/app/page.tsx"), "page").unwrap();
        std::fs::write(dir.path().join("node_modules/pkg/index.js"), "pkg").unwrap();
        let events = dir.path().join("events.jsonl");
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        let output = registry
            .execute("Bash", &json!({"command":"ls -R"}), &context)
            .unwrap();

        assert!(output.contains("./src/app"), "{output}");
        assert!(!output.contains("node_modules"), "{output}");
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains(r#""event":"inspect_command_normalized""#));
        assert!(event_text.contains(r#""original":"ls -R""#));
        assert!(event_text.contains("find . -maxdepth 3"));
    }

    #[test]
    fn bash_allows_system_prefixes_and_workspace_absolute_paths() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let package = dir.path().join("package.json");

        registry
            .execute("Bash", &json!({"command":"test -e /bin/sh"}), &context)
            .unwrap();
        registry
            .execute(
                "Bash",
                &json!({"command": format!("test -f {}", package.display())}),
                &context,
            )
            .unwrap();
    }

    #[test]
    fn classifies_recoverable_validation_errors() {
        let err = required_string(&json!({}), "pattern").unwrap_err();
        assert_eq!(tool_error_kind(&err), "missing_arg");
        assert!(recoverable_tool_error(&err));
        assert_eq!(missing_arg_name(&err).as_deref(), Some("pattern"));
    }

    #[test]
    fn classifies_bash_command_timeout_as_recoverable() {
        let err = anyhow::anyhow!("command_timeout: sleep 999");
        assert_eq!(tool_error_kind(&err), "command_timeout");
        assert!(recoverable_tool_error(&err));
    }

    #[test]
    fn normal_workspace_policy_blocks_anvil_metadata_read() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".anvil")).unwrap();
        std::fs::write(dir.path().join(".anvil/session.json"), "{}").unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let err = registry
            .execute("Read", &json!({"path":".anvil/session.json"}), &context)
            .unwrap_err();
        assert_eq!(tool_error_kind(&err), "workspace_policy_blocked");
        assert!(recoverable_tool_error(&err));
    }

    #[test]
    fn normal_task_blocks_anvil_consistently_for_read_glob_and_bash() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".anvil/plans")).unwrap();
        std::fs::write(dir.path().join(".anvil/plans/plan.yaml"), "secret").unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        for (tool, arguments) in [
            ("Read", json!({"path":".anvil/plans/plan.yaml"})),
            ("Glob", json!({"pattern":".anvil/plans/*.yaml"})),
            ("Bash", json!({"command":"ls .anvil/plans/"})),
        ] {
            let error = registry.execute(tool, &arguments, &context).unwrap_err();
            assert_eq!(tool_error_kind(&error), "workspace_policy_blocked");
            assert!(recoverable_tool_error(&error));
            let access = crate::tools::hidden_path::access_from_error(&error).unwrap();
            assert!(access.path.contains(".anvil/plans"), "{access:?}");
        }
    }

    #[test]
    fn glob_uses_ignore_walker() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        std::fs::write(dir.path().join("node_modules/pkg/index.js"), "").unwrap();
        std::fs::write(dir.path().join("my-node_modules-note.md"), "").unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Plan,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let output = registry
            .execute("Glob", &json!({"pattern":"**/*"}), &context)
            .unwrap();
        assert!(!output.contains("node_modules/pkg/index.js"));
        assert!(output.contains("my-node_modules-note.md"));
    }

    #[test]
    fn workdir_prefix_path_miss_is_recoverable_with_hint() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "ok").unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let err = registry
            .execute("Read", &json!({"path":"workdir/a.txt"}), &context)
            .unwrap_err();
        assert_eq!(tool_error_kind(&err), "path_not_found_recoverable");
        assert!(recoverable_tool_error(&err));
    }

    #[test]
    fn absolute_path_escape_remains_hard_failure() {
        let err = crate::tools::path_guard::resolve_existing(
            tempfile::tempdir().unwrap().path(),
            "/etc/passwd",
        )
        .unwrap_err();
        assert!(!recoverable_tool_error(&err));
    }

    #[test]
    fn recoverable_provider_aliases_are_executed() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        registry
            .execute(
                "Write",
                &json!({"arguments":{"file":"notes.txt","body":"ok"}}),
                &context,
            )
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("notes.txt")).unwrap(),
            "ok"
        );
    }

    #[test]
    fn unsafe_alias_path_is_not_recoverable() {
        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };
        let err = registry
            .execute(
                "Write",
                &json!({"arguments":{"file":"../secret.txt","body":"no"}}),
                &context,
            )
            .unwrap_err();
        assert_eq!(tool_error_kind(&err), "path_confinement_error");
        assert!(!recoverable_tool_error(&err));
    }

    #[test]
    fn credential_paths_survive_yes_and_allow() {
        use crate::tools::allow_policy::{AllowTarget, install};

        let registry = ToolRegistry::default();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "PRIVATE_TOKEN=H01_CANARY\n").unwrap();
        std::fs::write(dir.path().join(".env.example"), "PLACEHOLDER=1\n").unwrap();
        let context = ToolContext {
            root: dir.path().to_path_buf(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        let ceilings = [
            (true, Vec::new()),
            (false, vec![AllowTarget::Read]),
            (false, vec![AllowTarget::Write]),
            (false, vec![AllowTarget::BashVerify]),
            (
                false,
                vec![
                    AllowTarget::Read,
                    AllowTarget::Write,
                    AllowTarget::BashVerify,
                ],
            ),
        ];
        for (yes, allowed) in ceilings {
            let _policy = install(yes, &allowed);
            for (tool, arguments) in [
                ("Read", json!({"path": ".env"})),
                ("Glob", json!({"pattern": ".env"})),
                ("Grep", json!({"pattern": "TOKEN", "glob": ".env"})),
                ("Write", json!({"path": ".env", "content": "x"})),
                (
                    "Edit",
                    json!({"path": ".env", "old_string": "a", "new_string": "b"}),
                ),
                ("Bash", json!({"command": "cat .env"})),
            ] {
                let error = registry.execute(tool, &arguments, &context).unwrap_err();
                assert_eq!(
                    tool_error_kind(&error),
                    "workspace_policy_blocked",
                    "yes={yes} allow={allowed:?} {tool}: {error}"
                );
                assert!(!error.to_string().contains("H01_CANARY"), "{tool}");
            }
        }

        let _all = install(true, &[]);
        let template = registry
            .execute("Read", &json!({"path": ".env.example"}), &context)
            .unwrap();
        assert!(template.contains("PLACEHOLDER=1"), "{template}");
        registry
            .execute(
                "Write",
                &json!({"path": ".env.template", "content": "PLACEHOLDER=2\n"}),
                &context,
            )
            .unwrap();
    }

    fn issue1416_registry_root(name: &str) -> tempfile::TempDir {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/issue1416-registry-tests")
            .join(name);
        std::fs::create_dir_all(&base).unwrap();
        tempfile::tempdir_in(base).unwrap()
    }

    fn issue1416_event_lines(path: &std::path::Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn issue1416_registry_bash_uses_spill_dirs_and_refuses_boundaries() {
        use crate::tools::output_spill::{SpillSave, SpillStore, StreamKind, quote_spill_path};

        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = issue1416_registry_root("confinement");
        let workspace = temp.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let store_root = temp.path().join("spill");
        let now = std::time::SystemTime::now();
        let store = SpillStore::with_root(&store_root, "sess-registry", false, now, None);
        let SpillSave::Saved(saved) =
            store.save_bash(StreamKind::Stdout, "registry-bash-content\n")
        else {
            panic!("save");
        };
        let kev = store
            .save_kev_blob("blob_01", "registry-kev-content\n")
            .unwrap();
        let dirs = store.allowed_read_dirs();
        let bash_dir = store.bash_dir().unwrap();
        let bash_file_name = saved
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let canonical_bash_file = dirs[0].join(&bash_file_name);
        let bash_dir_quoted = quote_spill_path(&bash_dir.to_string_lossy());
        let link = bash_dir.join("link.log");
        std::os::unix::fs::symlink(&saved.path, &link).unwrap();
        let relative_link = workspace.join("spill-link");
        std::os::unix::fs::symlink(&saved.path, &relative_link).unwrap();
        let sibling = store.session_dir().unwrap().join("bash-sibling");
        std::fs::create_dir(&sibling).unwrap();
        std::fs::write(sibling.join("secret.txt"), "sibling").unwrap();
        let other = SpillStore::with_root(&store_root, "sess-other", false, now, None);
        let SpillSave::Saved(other_saved) = other.save_bash(StreamKind::Stdout, "other\n") else {
            panic!("save other");
        };

        let registry = ToolRegistry::default();
        registry.set_spill_handle(store.handle());
        let context = ToolContext {
            root: workspace.clone(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        for (command, expected) in [
            (
                format!("cat {}", quote_spill_path(&saved.path.to_string_lossy())),
                "registry-bash-content",
            ),
            (
                format!(
                    "cat {}",
                    quote_spill_path(&canonical_bash_file.to_string_lossy())
                ),
                "registry-bash-content",
            ),
            (
                format!("cat {}", quote_spill_path(&kev.to_string_lossy())),
                "registry-kev-content",
            ),
        ] {
            let output = registry
                .execute("Bash", &json!({"command": command}), &context)
                .unwrap_or_else(|err| panic!("{command}: {err:#}"));
            assert!(output.contains(expected), "{command}: {output}");
        }

        for command in [
            format!(
                "cat {}",
                quote_spill_path(&other_saved.path.to_string_lossy())
            ),
            format!(
                "cat {}",
                quote_spill_path(&sibling.join("secret.txt").to_string_lossy())
            ),
            format!("cat {bash_dir_quoted}/../bash/{bash_file_name}"),
            format!("cat {}", quote_spill_path(&link.to_string_lossy())),
            "cat spill-link".to_string(),
            format!("printf x > {bash_dir_quoted}/write.log"),
            format!("PATH={bash_dir_quoted} ls"),
            format!("cat {bash_dir_quoted}/*.log"),
        ] {
            let error = registry
                .execute("Bash", &json!({"command": command}), &context)
                .expect_err(&command);
            assert_eq!(
                tool_error_kind(&error),
                "bash_path_confinement_error",
                "{command}: {error:#}"
            );
        }
        assert!(!bash_dir.join("write.log").exists());
    }

    #[test]
    fn issue1416_registry_refuses_mutating_form_for_own_spill_file() {
        use crate::tools::output_spill::{SpillSave, SpillStore, StreamKind, quote_spill_path};
        use std::os::unix::fs::MetadataExt as _;

        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = issue1416_registry_root("mutateform");
        let workspace = temp.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let store_root = temp.path().join("spill");
        let store = SpillStore::with_root(
            &store_root,
            "sess-registry-readonly",
            false,
            std::time::SystemTime::now(),
            None,
        );
        let content = "alpha line\nbeta line\n";
        let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, content) else {
            panic!("save");
        };
        let p = quote_spill_path(&saved.path.to_string_lossy());
        let before_nlink = std::fs::symlink_metadata(&saved.path).unwrap().nlink();
        let registry = ToolRegistry::default();
        registry.set_spill_handle(store.handle());
        let context = ToolContext {
            root: workspace.clone(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: None,
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        for command in [
            format!("cat {p}"),
            format!("sed -n '1,5p' {p}"),
            format!("tail -c +1 {p} | head -c 100"),
        ] {
            let output = registry
                .execute("Bash", &json!({"command": command}), &context)
                .unwrap_or_else(|err| panic!("{command}: {err:#}"));
            assert!(output.contains("alpha line"), "{command}: {output}");
        }

        for (command, read_only_reason) in [
            (format!("sed -i '' 's/x/y/' {p}"), true),
            (format!("cat {p} | tee {p}"), false),
            (format!("A=1 cat {p}"), true),
            (format!("tail -f {p}"), true),
        ] {
            let error = registry
                .execute("Bash", &json!({"command": command}), &context)
                .expect_err(&command);
            let text = format!("{error:#}");
            assert!(
                text.contains("bash_path_confinement_error"),
                "{command}: {text}"
            );
            if read_only_reason {
                assert!(
                    text.contains("saved command output is read-only: use cat, head, tail, sed -n 'A,Bp', grep or wc, optionally joined by |"),
                    "{command}: {text}"
                );
            }
            assert_eq!(
                std::fs::read_to_string(&saved.path).unwrap(),
                content,
                "{command}"
            );
            assert_eq!(
                std::fs::symlink_metadata(&saved.path).unwrap().nlink(),
                before_nlink,
                "{command}"
            );
        }
    }

    #[test]
    fn issue1416_registry_emits_bash_reinspect_only_after_ok_and_bash_dir() {
        use crate::tools::output_spill::{SpillSave, SpillStore, StreamKind, quote_spill_path};

        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = issue1416_registry_root("reinspect");
        let workspace = temp.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let events = temp.path().join("events.jsonl");
        let store_root = temp.path().join("spill");
        let store = SpillStore::with_root(
            &store_root,
            "sess-reinspect",
            false,
            std::time::SystemTime::now(),
            None,
        );
        let SpillSave::Saved(bash_saved) = store.save_bash(StreamKind::Stdout, "bash-content\n")
        else {
            panic!("save");
        };
        let kev = store.save_kev_blob("blob_01", "kev-content\n").unwrap();
        let bash_dir = store.bash_dir().unwrap();
        let bash_file_name = bash_saved
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let registry = ToolRegistry::default();
        registry.set_spill_handle(store.handle());
        let context = ToolContext {
            root: workspace.clone(),
            mode: ExecutionMode::Act,
            auto_approve: true,
            interactive_approval: false,
            offline: false,
            workspace_policy: WorkspacePolicy::NormalTask,
            eval_events_path: Some(events.clone()),
            expected_paths: Vec::new(),
            protected_paths: Vec::new(),
        };

        let bash_command = format!(
            "cat {}",
            quote_spill_path(&bash_saved.path.to_string_lossy())
        );
        let result = registry
            .execute("Bash", &json!({"command": bash_command}), &context)
            .unwrap();
        let emitted = issue1416_event_lines(&events);
        let reinspects: Vec<&Value> = emitted
            .iter()
            .filter(|event| event["event"] == "bash_output_spill_reinspect")
            .collect();
        assert_eq!(reinspects.len(), 1, "{emitted:?}");
        assert_eq!(reinspects[0]["tool"], "Bash");
        assert_eq!(reinspects[0]["session_id"], "sess-reinspect");
        assert_eq!(reinspects[0]["reinspect_count"], 1);
        assert_eq!(reinspects[0]["returned_bytes"], result.len());

        let kev_command = format!("cat {}", quote_spill_path(&kev.to_string_lossy()));
        registry
            .execute("Bash", &json!({"command": kev_command}), &context)
            .unwrap();
        let emitted = issue1416_event_lines(&events);
        assert_eq!(
            emitted
                .iter()
                .filter(|event| event["event"] == "bash_output_spill_reinspect")
                .count(),
            1,
            "kev dir must not count as bash reinspect: {emitted:?}"
        );

        let blocked = format!(
            "cat {}/../bash/{bash_file_name}",
            quote_spill_path(&bash_dir.to_string_lossy())
        );
        let error = registry
            .execute("Bash", &json!({"command": blocked}), &context)
            .expect_err("parent component must be refused");
        assert_eq!(tool_error_kind(&error), "bash_path_confinement_error");
        let emitted = issue1416_event_lines(&events);
        assert_eq!(
            emitted
                .iter()
                .filter(|event| event["event"] == "bash_output_spill_reinspect")
                .count(),
            1,
            "an Err must not emit bash_output_spill_reinspect: {emitted:?}"
        );
    }
}
